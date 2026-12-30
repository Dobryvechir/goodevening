//! Saved S3 storages (`s3.toml` in the gm profile).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const DEFAULT_REGION: &str = "us-east-1";

/// One saved storage.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedS3 {
    /// Shown in the list and in the panel title; empty: the host is shown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// `http[s]://host[:port][/route]`
    pub endpoint: String,
    /// Empty: `us-east-1`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub region: String,
    #[serde(default)]
    pub access_key: String,
    /// Base64 in the file: this only keeps it from being read at a glance,
    /// it is not encryption. The file is private to the user on Unix.
    #[serde(default, skip_serializing_if = "String::is_empty", with = "obfuscated")]
    pub secret_key: String,
    /// Where the panel starts: `bucket[/folder]`; empty: the list of buckets.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub folder: String,
    /// `S3_EXEC_TOKEN` of the server; empty: commands cannot be executed.
    #[serde(default, skip_serializing_if = "String::is_empty", with = "obfuscated")]
    pub exec_token: String,
}

impl SavedS3 {
    /// The name of the storage for lists, titles and messages.
    pub fn label(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        Endpoint::parse(&self.endpoint).map(|e| format!("{}{}", e.host, e.route)).unwrap_or_else(|_| self.endpoint.clone())
    }

    /// Checks what the dialog cannot leave to the server.
    pub fn check(&self) -> Result<(), String> {
        Endpoint::parse(&self.endpoint)?;
        if self.access_key.is_empty() {
            return Err("The access key is empty".into());
        }
        Ok(())
    }
}

/// The address of a server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    /// `http` or `https`.
    pub scheme: &'static str,
    /// `host[:port]` as sent in the `Host` header (no default port).
    pub host: String,
    /// The path before the bucket: empty or `/s3`.
    pub route: String,
}

impl Endpoint {
    pub fn parse(s: &str) -> Result<Endpoint, String> {
        let s = s.trim();
        let bad = |why: &str| Err(format!("Endpoint: {why}\nExample: https://s3.example.com or http://127.0.0.1:9000/s3"));
        let Some((scheme, rest)) = s.split_once("://") else { return bad("it must start with http:// or https://") };
        let (scheme, default_port) = match scheme.to_ascii_lowercase().as_str() {
            "http" => ("http", ":80"),
            "https" => ("https", ":443"),
            _ => return bad("it must start with http:// or https://"),
        };
        let (host, route) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
        let host = host.strip_suffix(default_port).unwrap_or(host).to_ascii_lowercase();
        if host.is_empty() || host.starts_with(':') {
            return bad("the host is missing");
        }
        if host.contains('@') || s.contains(['?', '#']) || !s.is_ascii() || s.contains(|c: char| c.is_ascii_whitespace() || c.is_ascii_control()) {
            return bad("only a host, a port and a path are allowed");
        }
        Ok(Endpoint { scheme, host, route: route.trim_end_matches('/').to_string() })
    }

    pub fn url(&self) -> String {
        format!("{}://{}{}", self.scheme, self.host, self.route)
    }
}

mod obfuscated {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &str, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&data_encoding::BASE64.encode(v.as_bytes()))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
        let s = String::deserialize(d)?;
        let bytes = data_encoding::BASE64.decode(s.as_bytes()).map_err(serde::de::Error::custom)?;
        String::from_utf8(bytes).map_err(serde::de::Error::custom)
    }
}

#[derive(Default, Serialize, Deserialize)]
struct ConfigFile {
    #[serde(default)]
    storage: Vec<SavedS3>,
}

pub fn store_path() -> PathBuf {
    gm_config::profile_dir().join("s3.toml")
}

pub fn load(path: &Path) -> Result<Vec<SavedS3>, String> {
    match std::fs::read_to_string(path) {
        Ok(s) => toml::from_str::<ConfigFile>(&s).map(|f| f.storage).map_err(|e| format!("{}\n{e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{}\n{e}", path.display())),
    }
}

pub fn save(path: &Path, list: &[SavedS3]) -> Result<(), String> {
    let text = toml::to_string(&ConfigFile { storage: list.to_vec() }).map_err(|e| e.to_string())?;
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = path.with_extension("toml.tmp");
    let write = || -> std::io::Result<()> {
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        std::io::Write::write_all(&mut o.open(&tmp)?, text.as_bytes())?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| format!("{}\n{e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints() {
        let e = Endpoint::parse(" http://127.0.0.1:9000/s3/ ").unwrap();
        assert_eq!((e.scheme, e.host.as_str(), e.route.as_str()), ("http", "127.0.0.1:9000", "/s3"));
        assert_eq!(e.url(), "http://127.0.0.1:9000/s3");
        assert_eq!(Endpoint::parse("HTTPS://S3.Example.com:443").unwrap().url(), "https://s3.example.com");
        assert_eq!(Endpoint::parse("http://[::1]:80/").unwrap().url(), "http://[::1]");
        for bad in ["", "host:9000", "ftp://host", "http://", "http://:80", "http://u:p@host", "http://host/?a=b", "http://ho st"] {
            assert!(Endpoint::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn save_and_load() {
        let path = std::env::temp_dir().join(format!("gm-s3-config-{}", std::process::id())).join("s3.toml");
        assert_eq!(load(&path).unwrap(), Vec::new());
        let full = SavedS3 {
            name: "Work".into(),
            endpoint: "http://h:9000".into(),
            region: "eu-west-1".into(),
            access_key: "AK".into(),
            secret_key: "s3cret-пароль".into(),
            folder: "bucket/docs".into(),
            exec_token: "tok-en".into(),
        };
        let small = SavedS3 { endpoint: "https://x".into(), access_key: "a".into(), ..Default::default() };
        let list = vec![full.clone(), small.clone()];
        save(&path, &list).unwrap();
        assert_eq!(load(&path).unwrap(), list);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("s3cret") && !text.contains("tok-en"), "{text}");
        assert_eq!((full.label().as_str(), small.label().as_str()), ("Work", "x"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
