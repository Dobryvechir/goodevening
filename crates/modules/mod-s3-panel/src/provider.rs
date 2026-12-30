//! The panel of an S3 storage. `/` lists the buckets, `/bucket/a/b` the
//! objects whose keys start with `a/b/`: S3 has no folders, only keys with
//! slashes. An object named `folder/` stands for an empty folder.

use crate::client::{Client, Object, cancelled, is_fatal, other, with_path};
use gm_core::gm_vfs::{CancelToken, Caps, ChangeDir, Entry, Progress, ReadSeek, RemoteFile, VfsProvider, join_vpath, parent_vpath};
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `/bucket/a/b` → (`bucket`, `a/b`).
fn split(path: &str) -> (&str, &str) {
    let p = path.strip_prefix('/').unwrap_or(path);
    p.split_once('/').unwrap_or((p, ""))
}

/// The key prefix of a folder: `a/b` → `a/b/`; empty for a whole bucket.
fn folder_prefix(key: &str) -> String {
    if key.is_empty() || key.ends_with('/') { key.to_string() } else { format!("{key}/") }
}

fn base_name(p: &str) -> &str {
    let p = p.trim_end_matches('/');
    p.rsplit('/').next().unwrap_or(p)
}

/// Resolves `.`, `..` and repeated slashes in an absolute path.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Can `name` be a file name on this computer?
fn valid_local_name(name: &str, windows: bool) -> bool {
    if matches!(name, "" | "." | "..") || name.contains(['/', '\0']) {
        return false;
    }
    if !windows {
        return true;
    }
    let stem = name.split('.').next().unwrap_or("").trim_end().to_lowercase();
    let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|r| r.chars().count() == 1 && r.chars().all(|c| "123456789¹²³".contains(c)));
    let device = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul" | "conin$" | "conout$") || numbered("com") || numbered("lpt");
    !device && !name.ends_with(['.', ' ']) && !name.contains(|c: char| c < ' ' || "<>:\"|?*\\".contains(c))
}

/// The local path of the key part `relative`; refuses names that would leave
/// the folder or that this computer cannot store.
fn local_target(root: &Path, relative: &str) -> io::Result<PathBuf> {
    let mut p = root.to_path_buf();
    for part in relative.split('/') {
        if !valid_local_name(part, cfg!(windows)) {
            return Err(other(format!("\"{part}\" cannot be a file name on this computer")));
        }
        p.push(part);
    }
    Ok(p)
}

/// What could not be copied while the rest was.
#[derive(Default)]
struct Failures(Vec<String>);

impl Failures {
    /// Remembers a failure; an error that concerns everything ends the work.
    fn check(&mut self, what: &str, r: io::Result<()>) -> io::Result<()> {
        match r {
            Err(e) if is_fatal(&e) => Err(if e.kind() == io::ErrorKind::Interrupted { e } else { with_path(what)(e) }),
            Err(e) => {
                self.0.push(format!("{what}: {e}"));
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    fn finish(self) -> io::Result<()> {
        const SHOWN: usize = 6;
        match self.0.len() {
            0 => Ok(()),
            1 => Err(other(self.0[0].clone())),
            n => {
                let mut text = format!("{n} items were not copied:\n{}", self.0[..n.min(SHOWN)].join("\n"));
                if n > SHOWN {
                    text.push_str(&format!("\n… and {} more", n - SHOWN));
                }
                Err(other(text))
            }
        }
    }
}

pub struct S3Provider {
    client: Arc<Client>,
    /// `/`, `/bucket` or `/bucket/folder`.
    dir: String,
    /// The folder of the saved storage (`cd` or `cd ~`).
    home: String,
}

impl S3Provider {
    pub fn new(client: Arc<Client>, folder: &str) -> io::Result<S3Provider> {
        let home = normalize(folder.strip_prefix("s3://").unwrap_or(folder));
        let mut p = S3Provider { client, dir: "/".into(), home: home.clone() };
        if home == "/" {
            // Checks the address and the keys.
            p.client.buckets()?;
        } else {
            p.set_dir(&home)?;
        }
        Ok(p)
    }

    /// An absolute path for what the user typed.
    fn resolve(&self, p: &str) -> String {
        if p.starts_with('/') {
            normalize(p)
        } else if let Some(r) = p.strip_prefix('~').filter(|r| r.is_empty() || r.starts_with('/')) {
            normalize(&format!("{}{r}", self.home))
        } else {
            normalize(&format!("{}/{p}", self.dir))
        }
    }

    fn set_dir(&mut self, path: &str) -> io::Result<()> {
        let (bucket, key) = split(path);
        if !bucket.is_empty() && !self.client.folder_exists(bucket, &folder_prefix(key))? {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("{path}: no such folder")));
        }
        self.dir = path.to_string();
        Ok(())
    }

    /// The path of a panel item (its name is not interpreted in any way).
    /// It ends with `/` for a folder next to a file with the same name.
    fn item(&self, name: &str) -> String {
        join_vpath(&self.dir, name)
    }

    /// The objects of the item `path`: (is it a folder?, objects).
    fn objects(&self, path: &str) -> io::Result<(bool, Vec<Object>)> {
        let (bucket, key) = split(path);
        if !key.is_empty()
            && !key.ends_with('/')
            && let Some(size) = self.client.size(bucket, key).map_err(with_path(path))?
        {
            return Ok((false, vec![Object { key: key.to_string(), size, modified: None }]));
        }
        let list = self.client.list(bucket, &folder_prefix(key), false, None, &CancelToken::new()).map_err(with_path(path))?.objects;
        if list.is_empty() && !key.is_empty() {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("{path}: no such file or folder")));
        }
        Ok((true, list))
    }

    fn download_folder(&self, path: &str, root: &Path, objects: &[Object], failures: &mut Failures, progress: Progress) -> io::Result<()> {
        let (bucket, key) = split(path);
        let prefix = folder_prefix(key);
        std::fs::create_dir_all(root).map_err(with_path(root.display()))?;
        // Names that differ only in case would overwrite each other here.
        let mut targets: HashMap<String, &str> = HashMap::new();
        for o in objects {
            let label = format!("/{bucket}/{}", o.key);
            let relative = o.key.strip_prefix(&prefix).unwrap_or(&o.key);
            let mut one = || {
                if let Some(folder) = relative.strip_suffix('/') {
                    return std::fs::create_dir_all(local_target(root, folder)?);
                }
                if relative.is_empty() {
                    return Ok(());
                }
                let target = local_target(root, relative)?;
                if gm_platform::case_insensitive_names()
                    && let Some(other_key) = targets.insert(relative.to_lowercase(), &o.key)
                {
                    return Err(other(format!("has the same local name as {other_key}")));
                }
                if let Some(d) = target.parent() {
                    std::fs::create_dir_all(d)?;
                }
                self.client.download(bucket, &o.key, &target, &label, progress)
            };
            let r = one();
            failures.check(&label, r)?;
        }
        Ok(())
    }

    /// Uploads a local folder as the folder `path` (a bucket at the top level).
    fn upload_folder(&self, local: &Path, path: &str, failures: &mut Failures, progress: Progress) -> io::Result<()> {
        let (bucket, key) = split(path);
        if key.is_empty() {
            self.client.ensure_bucket(bucket).map_err(with_path(format!("Bucket {bucket}")))?;
        }
        let mut work = vec![(local.to_path_buf(), folder_prefix(key))];
        while let Some((dir, prefix)) = work.pop() {
            let label = dir.display().to_string();
            let entries = match std::fs::read_dir(&dir).and_then(|r| r.collect::<io::Result<Vec<_>>>()) {
                Ok(v) => v,
                Err(e) => {
                    failures.check(&label, Err(other(e.to_string())))?;
                    continue;
                }
            };
            if entries.is_empty() && !prefix.is_empty() {
                let r = self.client.put(bucket, &prefix, b"", "application/x-directory", &mut |_| true);
                failures.check(&label, r)?;
            }
            for e in entries {
                let p = e.path();
                let label = p.display().to_string();
                let name = e.file_name();
                let Some(name) = name.to_str() else {
                    failures.check(&label, Err(other("the name is not valid Unicode")))?;
                    continue;
                };
                let key = format!("{prefix}{name}");
                if !p.is_dir() {
                    let r = self.client.upload(&p, bucket, &key, &label, progress);
                    failures.check(&label, r)?;
                } else if e.file_type().is_ok_and(|t| t.is_symlink()) {
                    // Could point outside the folder or back to a parent.
                    failures.check(&label, Err(other("links to folders are skipped")))?;
                } else {
                    work.push((p, format!("{key}/")));
                }
            }
        }
        Ok(())
    }
}

impl VfsProvider for S3Provider {
    fn title(&self) -> String {
        self.client.label.clone()
    }
    fn current_dir(&self) -> String {
        self.dir.clone()
    }
    fn format(&self) -> &str {
        "s3"
    }
    fn caps(&self) -> Caps {
        Caps::READ | Caps::WRITE | Caps::DELETE | Caps::MKDIR | Caps::RENAME | Caps::EXEC
    }

    fn list(&mut self, cancel: &CancelToken) -> io::Result<Vec<Entry>> {
        let (bucket, key) = split(&self.dir);
        if bucket.is_empty() {
            let buckets = self.client.buckets()?;
            return Ok(buckets.into_iter().map(|(name, t)| Entry { name, is_dir: true, modified: t, created: t, ..Default::default() }).collect());
        }
        let prefix = folder_prefix(key);
        let l = self.client.list(bucket, &prefix, true, None, cancel).map_err(with_path(&self.dir))?;
        let short = |k: &str| k.strip_prefix(&prefix).unwrap_or(k).to_string();
        let shown = |n: &str| !matches!(n, "" | "." | "..");
        let mut v: Vec<Entry> = l
            .objects
            .into_iter()
            .map(|o| Entry { name: short(&o.key), size: o.size, modified: o.modified, ..Default::default() })
            // The object `folder/` is the folder itself.
            .filter(|e| shown(&e.name))
            .collect();
        let files: HashSet<String> = v.iter().map(|e| e.name.clone()).collect();
        for p in &l.prefixes {
            let mut name = short(p.strip_suffix('/').unwrap_or(p));
            if !shown(&name) {
                continue;
            }
            if files.contains(&name) {
                // A file and a folder with the same name.
                name.push('/');
            }
            v.push(Entry { name, is_dir: true, ..Default::default() });
        }
        for e in &mut v {
            e.hidden = e.name.starts_with('.');
        }
        Ok(v)
    }

    fn change_dir(&mut self, to: &str) -> io::Result<ChangeDir> {
        if to == ".." {
            if self.dir == "/" {
                return Ok(ChangeDir::Exit);
            }
            self.dir = parent_vpath(&self.dir);
            return Ok(ChangeDir::Changed);
        }
        self.set_dir(&self.resolve(to))?;
        Ok(ChangeDir::Changed)
    }

    fn open_read(&mut self, name: &str) -> io::Result<Box<dyn ReadSeek>> {
        let path = self.item(name);
        let (bucket, key) = split(&path);
        // Quick view needs the beginning only.
        let data = self.client.read_start(bucket, key, 16 << 20).map_err(with_path(&path))?;
        Ok(Box::new(io::Cursor::new(data)))
    }

    fn get_files(&mut self, names: &[String], dest: &Path, progress: Progress) -> io::Result<()> {
        let mut failures = Failures::default();
        for n in names {
            let path = self.item(n);
            if !progress(&path, 0) {
                return Err(cancelled());
            }
            let mut one = || {
                let target = local_target(dest, n.trim_end_matches('/'))?;
                let (is_dir, objects) = self.objects(&path)?;
                if is_dir {
                    return self.download_folder(&path, &target, &objects, &mut failures, progress);
                }
                let (bucket, key) = split(&path);
                self.client.download(bucket, key, &target, &path, progress)
            };
            let r = one();
            failures.check(&path, r)?;
        }
        failures.finish()
    }

    fn put_files(&mut self, src: &[PathBuf], progress: Progress) -> io::Result<()> {
        let mut failures = Failures::default();
        for s in src {
            let label = s.display().to_string();
            let mut one = || {
                let name = s.file_name().and_then(|n| n.to_str()).ok_or_else(|| other("the name is not valid Unicode"))?;
                let path = self.item(name);
                if s.is_dir() {
                    return self.upload_folder(s, &path, &mut failures, progress);
                }
                let (bucket, key) = split(&path);
                if key.is_empty() {
                    return Err(other("files can only be copied into a bucket"));
                }
                self.client.upload(s, bucket, key, &label, progress)
            };
            let r = one();
            failures.check(&label, r)?;
        }
        failures.finish()
    }

    fn delete(&mut self, names: &[String]) -> io::Result<()> {
        for n in names {
            let path = self.item(n);
            let (bucket, key) = split(&path);
            let keys: Vec<String> = self.objects(&path)?.1.into_iter().map(|o| o.key).collect();
            self.client.delete_all(bucket, &keys).map_err(with_path(&path))?;
            if key.is_empty() {
                self.client.delete_bucket(bucket).map_err(with_path(&path))?;
            }
        }
        Ok(())
    }

    fn delete_question(&self, names: &[String]) -> Option<String> {
        (self.dir == "/").then(|| match names {
            [one] => format!("Delete the bucket\n{one}\nwith everything in it?"),
            many => format!("Delete {} buckets\nwith everything in them?", many.len()),
        })
    }

    /// Moving a bucket away copies it; only F8 deletes buckets.
    fn delete_after_move(&self) -> bool {
        self.dir != "/"
    }

    fn mkdir(&mut self, name: &str) -> io::Result<()> {
        let path = self.resolve(name);
        let (bucket, key) = split(&path);
        if bucket.is_empty() {
            return Ok(());
        }
        if key.is_empty() {
            return self.client.create_bucket(bucket).map_err(with_path(bucket));
        }
        if self.client.size(bucket, key).map_err(with_path(&path))?.is_some() {
            return Err(other(format!("{path}: a file with this name exists")));
        }
        let marker = format!("{key}/");
        self.client.put(bucket, &marker, b"", "application/x-directory", &mut |_| true).map_err(with_path(&path))
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        if self.dir == "/" {
            return Err(other("Buckets cannot be renamed"));
        }
        let to = to.trim();
        let src = self.item(from);
        let mut dst = self.resolve(to);
        let exists = |p: &str| -> io::Result<bool> {
            let (b, k) = split(p);
            if b.is_empty() {
                return Ok(true);
            }
            Ok((!k.is_empty() && self.client.size(b, k)?.is_some()) || self.client.folder_exists(b, &folder_prefix(k))?)
        };
        let source = src.trim_end_matches('/');
        if dst == source {
            return Ok(());
        }
        // Into an existing folder: keep the name.
        let (b, k) = split(&dst);
        if to.ends_with('/') || k.is_empty() || self.client.folder_exists(b, &folder_prefix(k)).map_err(with_path(&dst))? {
            dst = join_vpath(&dst, base_name(&src));
            if dst == source {
                return Ok(());
            }
        }
        if split(&dst).1.is_empty() {
            return Err(other("Files and folders can only be moved into a bucket"));
        }
        if exists(&dst).map_err(with_path(&dst))? {
            return Err(other(format!("{dst}: already exists")));
        }
        let (is_dir, objects) = self.objects(&src)?;
        if is_dir && dst.starts_with(&format!("{source}/")) {
            return Err(other("A folder cannot be moved into itself"));
        }
        let ((bucket, key), (to_bucket, to_key)) = (split(&src), split(&dst));
        let prefix = if is_dir { folder_prefix(key) } else { key.to_string() };
        let to_prefix = if is_dir { folder_prefix(to_key) } else { to_key.to_string() };
        // S3 cannot rename: everything is copied, and only then deleted.
        for o in &objects {
            let rest = o.key.strip_prefix(&prefix).unwrap_or_default();
            self.client.copy((bucket, &o.key), (to_bucket, &format!("{to_prefix}{rest}")), o.size).map_err(with_path(&o.key))?;
        }
        let keys: Vec<String> = objects.into_iter().map(|o| o.key).collect();
        self.client.delete_all(bucket, &keys).map_err(with_path(&src))
    }

    fn remote_file(&mut self, name: &str) -> Option<Box<dyn RemoteFile>> {
        Some(Box::new(S3File { client: self.client.clone(), path: self.item(name) }))
    }

    /// Without a token, `execute` tells how to set it: the command must not
    /// run on this computer instead.
    fn can_execute(&self) -> bool {
        true
    }

    fn execute(&mut self, line: &str) -> io::Result<()> {
        // Buckets are folders in the root folder of the server.
        let cwd = self.dir.trim_start_matches('/');
        crate::shell::run(&self.client, if cwd.is_empty() { "." } else { cwd }, line)
    }

    /// Programs and scripts run on the server, other files are viewed.
    fn run_line(&self, name: &str) -> Option<String> {
        let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
        let for_windows = matches!(ext.as_str(), "exe" | "com" | "bat" | "cmd");
        let for_unix = matches!(ext.as_str(), "sh" | "run");
        if !(for_windows || for_unix) || !self.client.can_execute() {
            return None;
        }
        match self.client.is_windows() {
            Ok(true) if for_windows => Some(format!("\"{name}\"")),
            Ok(false) if for_unix => Some(format!("'./{}'", name.replace('\'', "'\\''"))),
            _ => None,
        }
    }

    fn info_lines(&self) -> Vec<(String, String)> {
        let c = &self.client;
        vec![
            ("Endpoint".into(), c.endpoint.url()),
            ("Region".into(), c.region.clone()),
            ("Access key".into(), c.access_key.clone()),
            ("Commands".into(), if c.can_execute() { "yes" } else { "no token" }.into()),
        ]
    }

    fn as_any(&mut self) -> &mut dyn Any {
        self
    }
}

/// An object edited through a local copy.
struct S3File {
    client: Arc<Client>,
    path: String,
}

impl RemoteFile for S3File {
    fn label(&self) -> String {
        format!("{}:{}", self.client.label, self.path)
    }
    fn name(&self) -> String {
        let n = base_name(&self.path);
        if valid_local_name(n, cfg!(windows)) { n.to_string() } else { "file".into() }
    }
    fn download(&mut self, dest: &Path) -> io::Result<()> {
        let (bucket, key) = split(&self.path);
        self.client.download(bucket, key, dest, &self.path, &mut |_, _| true)
    }
    fn upload(&mut self, src: &Path) -> io::Result<()> {
        let (bucket, key) = split(&self.path);
        self.client.upload(src, bucket, key, &self.path, &mut |_, _| true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(split("/"), ("", ""));
        assert_eq!(split("/b"), ("b", ""));
        assert_eq!(split("/b/a/c"), ("b", "a/c"));
        assert_eq!(folder_prefix(""), "");
        assert_eq!(folder_prefix("a/b"), "a/b/");
        assert_eq!(base_name("/a/b/"), "b");
        assert_eq!(normalize("/a//b/./c/../d/"), "/a/b/d");
        assert_eq!(normalize("/../.."), "/");
        assert_eq!(normalize("bucket/x/"), "/bucket/x");
    }

    #[test]
    fn local_names() {
        for good in ["a", "a b.txt", ".bashrc", "común", "com", "com10", "console.txt"] {
            assert!(valid_local_name(good, true), "{good}");
        }
        for bad in ["", ".", "..", "a:b", "a\\b", "a.", "a ", "NUL", "con.txt", "Com1.log", "x\n"] {
            assert!(!valid_local_name(bad, true), "{bad}");
        }
        assert!(valid_local_name("a:b", false) && !valid_local_name("..", false));
        assert!(local_target(Path::new("r"), "a/../../b").is_err());
        assert_eq!(local_target(Path::new("r"), "a/b").unwrap(), Path::new("r").join("a").join("b"));
    }
}
