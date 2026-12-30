//! S3 Storage panel: Alt+F1/Alt+F2 → "S3 Storage" lists the saved storages
//! (Enter opens, Ins/+ adds, F4 edits, Del deletes). Each has an endpoint,
//! the access and secret keys, and optionally a name, a region, a starting
//! folder (`bucket[/folder]`) and a command token.
//!
//! The storage is then shown in the panel like a disk: buckets are the
//! folders at the top, keys with slashes are files in folders. Copy and move
//! work in both directions, F3/F4 work on a local copy that is uploaded
//! again when the editor saves it. Servers with the `/_exec` extension also
//! run command lines in the folder of the panel, if the token is set.
//! Also `s3:[name][/bucket/folder]` on the command line.
#![forbid(unsafe_code)]

mod client;
mod config;
mod provider;
mod shell;
mod sign;

use client::{Client, server_error};
use config::SavedS3;
use gm_core::gm_term::{KeyChord, KeyCode};
use gm_core::gm_ui::dialog::DialogBuilder;
use gm_core::gm_ui::message::{draw_box, error};
use gm_core::gm_ui::{MenuItem, MenuResult, Ui, VMenu, message_warn};
use gm_core::{CommandSpec, Ctx, DriveItem, Module};
use std::sync::Arc;

const TITLE: &str = "S3 Storage";

#[derive(Default)]
pub struct S3Panel;

impl Module for S3Panel {
    fn id(&self) -> &'static str {
        "s3_panel"
    }
    fn title(&self) -> String {
        TITLE.into()
    }
    fn commands(&self) -> Vec<CommandSpec> {
        vec![CommandSpec { id: "s3", title: "S&3 Storage".into() }]
    }
    fn run_command(&self, _id: &str, ctx: &mut Ctx) {
        storages_menu(ctx);
    }
    fn prefixes(&self) -> &[&'static str] {
        &["s3"]
    }
    fn open_prefix(&self, ctx: &mut Ctx, _prefix: &str, arg: &str) -> bool {
        let arg = arg.trim();
        if arg.is_empty() {
            storages_menu(ctx);
            return true;
        }
        let list = match config::load(&config::store_path()) {
            Ok(l) => l,
            Err(e) => {
                error(ctx.ui, TITLE, &format!("Cannot read the saved storages\n{e}"));
                return true;
            }
        };
        match find(&list, arg) {
            Some(c) => drop(open(ctx, &c)),
            None => error(ctx.ui, TITLE, &format!("No saved storage has this name\n{arg}")),
        }
        true
    }
    fn drive_menu_items(&self) -> Vec<DriveItem> {
        vec![DriveItem { id: 0, title: TITLE.into() }]
    }
    fn open_drive_item(&self, _id: usize, ctx: &mut Ctx) {
        storages_menu(ctx);
    }
}

/// The storage for `name[/bucket/folder]`; the longest matching name wins.
fn find(list: &[SavedS3], arg: &str) -> Option<SavedS3> {
    let rest = |c: &SavedS3| arg.strip_prefix(&c.label()).filter(|r| r.is_empty() || r.starts_with('/')).map(String::from);
    let best = list.iter().filter(|c| rest(c).is_some()).max_by_key(|c| c.label().len())?;
    let mut c = best.clone();
    if let Some(r) = rest(best).filter(|r| !r.is_empty()) {
        c.folder = r;
    }
    Some(c)
}

fn busy(ui: &mut Ui, line: String) {
    let bg = ui.term.last_frame().clone();
    draw_box(ui, &bg, TITLE, &[line]);
}

/// The saved storages: Enter opens, Ins/+ (or the last item) adds, F4 edits, Del deletes.
fn storages_menu(ctx: &mut Ctx) {
    let path = config::store_path();
    let mut list = match config::load(&path) {
        Ok(l) => l,
        Err(e) => {
            error(ctx.ui, TITLE, &format!("Cannot read the saved storages\n{e}"));
            return;
        }
    };
    let mut sel = 0;
    loop {
        let mut items: Vec<MenuItem> = list
            .iter()
            .map(|c| {
                let hint = if c.name.is_empty() { c.folder.clone() } else { format!("{} {}", c.endpoint, c.folder).trim_end().to_string() };
                MenuItem::with_hint(c.label().replace('&', "&&"), hint.replace('&', "&&"))
            })
            .collect();
        if !items.is_empty() {
            items.push(MenuItem::separator());
        }
        let add_index = items.len();
        items.push(MenuItem::new("Add a new storage…"));
        let mut m = VMenu::new(TITLE, items);
        m.bottom = "Enter Ins/+ F4 Del".into();
        m.min_width = 50;
        m.pass_keys = vec![KeyChord::plain(KeyCode::Insert), KeyChord::plain(KeyCode::F(4)), KeyChord::plain(KeyCode::Delete)];
        m.select(sel.min(add_index));
        let edit = match m.run(ctx.ui) {
            MenuResult::Selected(i) if i < list.len() => {
                if open(ctx, &list[i]) {
                    return;
                }
                sel = i;
                continue;
            }
            MenuResult::Selected(_) => None,
            MenuResult::Key(k, i) if k.code == KeyCode::Delete => {
                if i < list.len() {
                    let q = format!("Delete the storage from this list\n{}?", list[i].label());
                    if message_warn(ctx.ui, TITLE, &q, &["Delete", "Cancel"]) == Some(0) {
                        list.remove(i);
                        persist(ctx.ui, &path, &list);
                    }
                }
                sel = i;
                continue;
            }
            MenuResult::Key(k, i) if k.code == KeyCode::F(4) && i < list.len() => Some(i),
            MenuResult::Key(_, _) => None,
            _ => return,
        };
        let init = edit.and_then(|i| list.get(i).cloned()).unwrap_or_default();
        let Some(c) = edit_dialog(ctx.ui, &init) else {
            sel = edit.unwrap_or(add_index);
            continue;
        };
        match edit {
            Some(i) => {
                list[i] = c;
                sel = i;
            }
            None => {
                list.push(c);
                sel = list.len() - 1;
            }
        }
        persist(ctx.ui, &path, &list);
    }
}

fn persist(ui: &mut Ui, path: &std::path::Path, list: &[SavedS3]) {
    if let Err(e) = config::save(path, list) {
        error(ui, TITLE, &format!("Cannot save the storages\n{e}"));
    }
}

/// The add/edit dialog; None if cancelled.
fn edit_dialog(ui: &mut Ui, init: &SavedS3) -> Option<SavedS3> {
    let mut cur = init.clone();
    loop {
        let mut b = DialogBuilder::new(TITLE, 70);
        b.text("&Name (optional)");
        let name = b.edit(&cur.name, Some("S3Name"));
        b.text("&Endpoint: http[s]://host[:port][/route]");
        let endpoint = b.edit(&cur.endpoint, Some("S3Endpoint"));
        b.text(format!("&Region (optional; empty: {})", config::DEFAULT_REGION));
        let region = b.edit(&cur.region, Some("S3Region"));
        b.text("&Access key");
        let access = b.edit(&cur.access_key, Some("S3AccessKey"));
        b.text("&Secret key (empty: ask)");
        let secret = b.password(&cur.secret_key);
        b.text("&Folder: bucket[/folder] (optional; empty: all buckets)");
        let folder = b.edit(&cur.folder, Some("S3Folder"));
        b.text("Command &token, S3_EXEC_TOKEN (optional)");
        let token = b.password(&cur.exec_token);
        b.separator();
        b.ok_cancel();
        let mut d = b.build();
        let cancel = d.items.len() - 1;
        let r = d.run(ui)?;
        if r == cancel {
            return None;
        }
        let text = |i: usize| d.text(i).trim().to_string();
        cur = SavedS3 {
            name: text(name),
            endpoint: text(endpoint),
            region: text(region),
            access_key: text(access),
            secret_key: text(secret),
            folder: text(folder),
            exec_token: text(token),
        };
        match cur.check() {
            Ok(()) => return Some(cur),
            Err(e) => error(ui, TITLE, &e),
        }
    }
}

fn ask_secret(ui: &mut Ui, prompt: &str, retry: bool) -> Option<String> {
    let mut b = DialogBuilder::new(TITLE, 64);
    if retry {
        b.text("The secret key is wrong, please try again.");
    }
    b.text(prompt);
    let e = b.password("");
    b.separator();
    b.ok_cancel();
    let mut d = b.build();
    let cancel = d.items.len() - 1;
    let r = d.run(ui)?;
    if r == cancel {
        return None;
    }
    Some(d.text(e).trim().to_string())
}

/// Shows the storage in the active panel. Returns false if it did not
/// happen (cancelled or failed; the reason was shown).
fn open(ctx: &mut Ctx, c: &SavedS3) -> bool {
    let mut c = c.clone();
    let label = c.label();
    let mut retry = false;
    loop {
        if c.secret_key.is_empty() || retry {
            let Some(s) = ask_secret(ctx.ui, &format!("Secret key of {} on {label}:", c.access_key), retry) else { return false };
            c.secret_key = s;
        }
        busy(ctx.ui, format!("Connecting to {label}…"));
        let client = match Client::new(&c) {
            Ok(c) => Arc::new(c),
            Err(e) => {
                error(ctx.ui, TITLE, &e);
                return false;
            }
        };
        match provider::S3Provider::new(client, &c.folder) {
            Ok(p) => {
                ctx.active.push_provider(Box::new(p), format!("{label}:"));
                return true;
            }
            Err(e) if server_error(&e).is_some_and(|e| e.code == "SignatureDoesNotMatch") => retry = true,
            Err(e) => {
                let hint = if c.folder.is_empty() && server_error(&e).is_some_and(|e| e.code == "AccessDenied") {
                    "\nIf the keys may not list the buckets, set the folder (F4)."
                } else {
                    ""
                };
                error(ctx.ui, TITLE, &format!("Cannot open {label}\n{e}{hint}"));
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_by_name() {
        let s = |name: &str| SavedS3 { name: name.into(), endpoint: "http://h:9000/s3".into(), folder: "start".into(), ..Default::default() };
        let list = [s("work"), s("work/old"), s("")];
        assert_eq!(find(&list, "work").unwrap().folder, "start");
        assert_eq!(find(&list, "work/b/x").unwrap().folder, "/b/x");
        assert_eq!(find(&list, "work/old/b").unwrap().name, "work/old");
        assert_eq!(find(&list, "h:9000/s3/b").unwrap().folder, "/b");
        assert!(find(&list, "workshop").is_none());
    }
}

/// End-to-end test against a real server. Runs only when `GM_S3_TEST` is
/// `endpoint|access key|secret key|command token` (an empty token skips the
/// commands). Creates and deletes the bucket `gm-s3-e2e-<process id>`.
#[cfg(test)]
mod e2e;
