//! User menu (F2, `usermenu.cpp`) and metasymbols (`fnparse.cpp`).
//!
//! `GmMenu.ini` format (same as Far's `FarMenu.ini`):
//!
//! ```text
//! A:  Archive the current file
//!     tar czf !.tgz !.!
//! S:  Submenu {
//!     1:  First item
//!         echo !.!
//! }
//! ```

use crate::app::App;
use gm_i18n::{MsgId, msg, plain};
use gm_term::{KeyChord, KeyCode};
use gm_ui::dialog::DialogBuilder;
use gm_ui::{MenuItem, MenuResult, VMenu};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct MenuEntry {
    pub hotkey: String,
    pub label: String,
    pub commands: Vec<String>,
    pub submenu: Option<Vec<MenuEntry>>,
}

pub fn parse(text: &str) -> Vec<MenuEntry> {
    fn level(lines: &mut std::iter::Peekable<std::str::Lines>) -> Vec<MenuEntry> {
        let mut out: Vec<MenuEntry> = Vec::new();
        while let Some(&line) = lines.peek() {
            let t = line.trim_end();
            if t.trim() == "}" {
                lines.next();
                return out;
            }
            lines.next();
            if t.trim().is_empty() || t.trim_start().starts_with(';') {
                continue;
            }
            if !t.starts_with([' ', '\t']) {
                let (hk, label) = match t.split_once(':') {
                    Some((h, l)) => (h.trim().to_string(), l.trim().to_string()),
                    None => (String::new(), t.trim().to_string()),
                };
                if let Some(l) = label.strip_suffix('{') {
                    let sub = level(lines);
                    out.push(MenuEntry { hotkey: hk, label: l.trim().to_string(), commands: Vec::new(), submenu: Some(sub) });
                } else {
                    out.push(MenuEntry { hotkey: hk, label, commands: Vec::new(), submenu: None });
                }
            } else if let Some(last) = out.last_mut() {
                let c = t.trim();
                if c == "}" {
                    return out;
                }
                last.commands.push(c.to_string());
            }
        }
        out
    }
    let mut it = text.lines().peekable();
    level(&mut it)
}

fn local_menu_path(app: &mut App) -> PathBuf {
    app.work_dir().join("GmMenu.ini")
}

pub fn show(app: &mut App) {
    let local = local_menu_path(app);
    let (path, title) = if local.is_file() { (local, "Local menu") } else { (gm_config::global_user_menu_path(), "Main menu") };
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let entries = parse(&text);
    if entries.is_empty() {
        let r = gm_ui::message(
            &mut app.ui,
            msg(MsgId::MMenuUserMenu),
            &format!("{}\n\nThe user menu is empty. Edit it now?", path.display()),
            &[msg(MsgId::MYes), msg(MsgId::MNo)],
        );
        if r == Some(0) {
            seed_menu(&path);
            app.open_editor(&path, None);
        }
        return;
    }
    run_menu(app, &entries, title, &path);
}

fn seed_menu(path: &Path) {
    if path.exists() {
        return;
    }
    let sample = if cfg!(windows) {
        "D:  Show the folder size\n    dir /s !.!\nE:  Open with the associated program\n    start \"\" \"!.!\"\n"
    } else {
        "D:  Disk usage of the current item\n    du -sh !.!\nE:  Open with the associated program\n    xdg-open !.!\n"
    };
    let _ = std::fs::write(path, sample);
}

fn run_menu(app: &mut App, entries: &[MenuEntry], title: &str, path: &Path) {
    let items = entries
        .iter()
        .map(|e| {
            let hk = if e.hotkey.chars().count() == 1 { format!("&{}", e.hotkey) } else { e.hotkey.clone() };
            let label = if e.submenu.is_some() { format!("{} »", e.label) } else { e.label.clone() };
            MenuItem::new(format!("{hk:<4} {label}"))
        })
        .collect();
    let mut m = VMenu::new(title, items);
    m.bottom = "F4=edit".into();
    m.pass_keys = vec![KeyChord::plain(KeyCode::F(4))];
    // F-key hotkeys ("F1:") select directly.
    for (i, e) in entries.iter().enumerate() {
        if let Some(k) = KeyChord::parse(&e.hotkey).filter(|k| matches!(k.code, KeyCode::F(_))) {
            m.pass_keys.push(k);
            let _ = i;
        }
    }
    match m.run(&mut app.ui) {
        MenuResult::Selected(i) => run_entry(app, &entries[i], path),
        MenuResult::Key(k, _) if k.code == KeyCode::F(4) && k.mods.0 == 0 => {
            seed_menu(path);
            app.open_editor(path, None);
        }
        MenuResult::Key(k, _) => {
            if let Some(e) = entries.iter().find(|e| KeyChord::parse(&e.hotkey) == Some(k)) {
                let e = e.clone();
                run_entry(app, &e, path);
            }
        }
        _ => {}
    }
}

fn run_entry(app: &mut App, e: &MenuEntry, path: &Path) {
    if let Some(sub) = &e.submenu {
        let sub = sub.clone();
        run_menu(app, &sub, &e.label, path);
        return;
    }
    let Some(commands) = fill_placeholders(app, &e.label, &e.commands) else { return };
    for c in &commands {
        let Some(line) = expand(app, c) else { return };
        crate::exec::execute_line(app, &line);
    }
}

/// A `${{label}}` occurrence: byte range of the whole placeholder and its label.
struct Placeholder {
    start: usize,
    end: usize,
    label: String,
}

/// Finds every `${{label}}` in one command line (the `}}` must follow on the same line).
fn find_placeholders(line: &str) -> Vec<Placeholder> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(off) = line[pos..].find("${{") {
        let start = pos + off;
        let body = start + 3;
        match line[body..].find("}}") {
            Some(len) => {
                let end = body + len + 2;
                out.push(Placeholder { start, end, label: line[body..body + len].to_string() });
                pos = end;
            }
            None => break,
        }
    }
    out
}

/// Replaces the placeholders of `line` with `values` (in order). `!` in the
/// values is doubled so metasymbol expansion leaves the user's text intact.
fn substitute(line: &str, found: &[Placeholder], values: &mut impl Iterator<Item = String>) -> String {
    let mut out = String::with_capacity(line.len());
    let mut pos = 0;
    for p in found {
        out.push_str(&line[pos..p.start]);
        out.push_str(&values.next().unwrap_or_default().replace('!', "!!"));
        pos = p.end;
    }
    out.push_str(&line[pos..]);
    out
}

/// How a placeholder is asked for, parsed from its body.
#[derive(Debug, PartialEq)]
enum Field {
    /// `${{label}}` or `${{label: initial value}}`: a text input.
    Text { label: String, init: String },
    /// `${{label: [a,*b,c]}}` (multi = true, checkboxes) or
    /// `${{label: (a,*b,c)}}` (multi = false, radio buttons).
    /// `on` marks the items that start selected (the ones written with `*`).
    Choice { label: String, items: Vec<String>, on: Vec<bool>, sep: char, multi: bool },
}

impl Field {
    fn label(&self) -> &str {
        match self {
            Field::Text { label, .. } | Field::Choice { label, .. } => label,
        }
    }
}

/// Parses a placeholder body (`label` or `label: spec`).
fn parse_field(body: &str) -> Field {
    let Some((label, spec)) = body.split_once(':') else {
        return Field::Text { label: body.trim().to_string(), init: String::new() };
    };
    let label = label.trim().to_string();
    let spec = spec.trim();
    let inner = if let Some(s) = spec.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        Some((s, true))
    } else {
        spec.strip_prefix('(').and_then(|s| s.strip_suffix(')')).map(|s| (s, false))
    };
    let Some((inner, multi)) = inner else {
        return Field::Text { label, init: spec.to_string() };
    };
    let inner = inner.trim();
    let sep = [';', ',', ' '].into_iter().find(|&c| inner.contains(c)).unwrap_or(';');
    let raw: Vec<&str> = if sep == ' ' { inner.split_whitespace().collect() } else { inner.split(sep).map(str::trim).collect() };
    let mut items = Vec::with_capacity(raw.len());
    let mut on = Vec::with_capacity(raw.len());
    for r in raw {
        let (item, star) = match r.strip_prefix('*') {
            Some(rest) => (rest.trim_start(), true),
            None => (r, false),
        };
        items.push(item.to_string());
        // A radio group starts with at most one button on.
        on.push(star && (multi || !on.contains(&true)));
    }
    Field::Choice { label, items, on, sep, multi }
}

/// Text shown for a choice item: `&` is literal and an empty item is visible.
fn choice_text(item: &str) -> String {
    if item.is_empty() { "<empty>".to_string() } else { item.replace('&', "&&") }
}

/// If the commands contain `${{label}}` placeholders, asks for their values
/// in one dialog and returns the commands with the values substituted.
/// Returns `None` when the user cancels.
fn fill_placeholders(app: &mut App, title: &str, commands: &[String]) -> Option<Vec<String>> {
    let found: Vec<Vec<Placeholder>> = commands.iter().map(|c| find_placeholders(c)).collect();
    if found.iter().all(Vec::is_empty) {
        return Some(commands.to_vec());
    }
    let fields: Vec<Field> = found.iter().flatten().map(|p| parse_field(&p.label)).collect();
    let mut lines: Vec<String> = vec![title.to_string()];
    for f in &fields {
        lines.push(f.label().to_string());
        if let Field::Choice { items, .. } = f {
            lines.extend(items.iter().map(|i| format!("[x] {}", choice_text(i))));
        }
    }
    let line_refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let width = DialogBuilder::fit_width(&line_refs, 60, app.ui.term.size().0.saturating_sub(4).max(60));
    let mut b = DialogBuilder::new(title, width);
    // For every field, the indexes of its dialog items.
    let controls: Vec<Vec<usize>> = fields
        .iter()
        .map(|f| {
            b.text(f.label().to_string());
            match f {
                Field::Text { init, .. } => vec![b.edit(init, Some("UserMenuVar"))],
                Field::Choice { items, on, multi, .. } => items
                    .iter()
                    .zip(on)
                    .enumerate()
                    .map(|(k, (item, &on))| {
                        let t = choice_text(item);
                        if *multi { b.checkbox(t, on) } else { b.radio(t, on, k == 0) }
                    })
                    .collect(),
            }
        })
        .collect();
    b.separator();
    let run = b.buttons(&["&Run", msg(MsgId::MCancel)], 0);
    let mut d = b.build();
    if d.run(&mut app.ui) != Some(run) {
        return None;
    }
    let mut values = fields.iter().zip(&controls).map(|(f, ids)| match f {
        Field::Text { .. } => d.text(ids[0]),
        Field::Choice { items, sep, .. } => {
            let chosen: Vec<&str> =
                items.iter().zip(ids).filter(|&(_, &i)| d.checked(i)).map(|(s, _)| s.as_str()).collect();
            chosen.join(&sep.to_string())
        }
    });
    Some(commands.iter().zip(&found).map(|(c, f)| substitute(c, f, &mut values)).collect())
}

/// F9 → Commands → Edit user menu.
pub fn edit_menu_file(app: &mut App) {
    let items = vec![MenuItem::new("&Main menu"), MenuItem::new("&Local menu")];
    let mut m = VMenu::new(plain(MsgId::MMenuUserMenu), items);
    let path = match m.run(&mut app.ui) {
        MenuResult::Selected(0) => gm_config::global_user_menu_path(),
        MenuResult::Selected(_) => local_menu_path(app),
        _ => return,
    };
    seed_menu(&path);
    app.open_editor(&path, None);
}

/// Ctrl+G: apply a command (with metasymbols) to every selected file.
pub fn apply_command(app: &mut App) {
    let mut b = DialogBuilder::new(plain(MsgId::MMenuApplyCommand), 72);
    b.text("Command (!.! = file name):");
    let e = b.edit("", Some("ApplyCmd"));
    b.separator();
    b.ok_cancel();
    let mut d = b.build();
    if d.run(&mut app.ui).is_none() {
        return;
    }
    let template = d.text(e);
    if template.trim().is_empty() {
        return;
    }
    let names = app.active().files.targets();
    for n in names {
        app.active().files.set_cursor_name(&n);
        let Some(line) = expand_for(app, &template, Some(&n)) else { return };
        crate::exec::execute_line(app, &line);
    }
}

/// Expands Far metasymbols in `template` for the current item.
/// Returns `None` if the user cancelled a `!?prompt?default!` input.
pub fn expand(app: &mut App, template: &str) -> Option<String> {
    expand_for(app, template, None)
}

fn expand_for(app: &mut App, template: &str, name: Option<&str>) -> Option<String> {
    let mut out = String::new();
    let chars: Vec<char> = template.chars().collect();
    let mut i = 0;
    let mut passive = false;
    let quote = gm_platform::shell::quote;
    while i < chars.len() {
        if chars[i] != '!' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let rest: String = chars[i + 1..].iter().collect();
        let (slot_name, slot_dir, slot_sel) = {
            let s = if passive { app.passive() } else { app.active() };
            let n = name.map(String::from).filter(|_| !passive).or_else(|| s.files.current_name()).unwrap_or_default();
            (n, s.files.local_dir().unwrap_or_else(|| s.files.base_dir()), s.files.targets())
        };
        let stem = match slot_name.rfind('.') {
            Some(p) if p > 0 => slot_name[..p].to_string(),
            _ => slot_name.clone(),
        };
        let ext = match slot_name.rfind('.') {
            Some(p) if p > 0 => slot_name[p + 1..].to_string(),
            _ => String::new(),
        };
        let mut consumed = 1;
        if rest.starts_with('!') {
            out.push('!');
            consumed = 2;
        } else if rest.starts_with(".!") {
            out.push_str(&slot_name);
            consumed = 3;
        } else if rest.starts_with("~") {
            out.push_str(&stem);
            consumed = 2;
        } else if rest.starts_with("`") {
            out.push_str(&ext);
            consumed = 2;
        } else if rest.starts_with('\\') || rest.starts_with('/') {
            let mut d = slot_dir.display().to_string();
            if !d.ends_with(std::path::MAIN_SEPARATOR) {
                d.push(std::path::MAIN_SEPARATOR);
            }
            out.push_str(&d);
            consumed = 2;
        } else if rest.starts_with("=\\") || rest.starts_with("=/") {
            out.push_str(&slot_dir.display().to_string());
            consumed = 3;
        } else if rest.starts_with(':') {
            let root = gm_platform::drives::volume_root(&slot_dir).display().to_string();
            out.push_str(root.trim_end_matches(['\\', '/']));
            consumed = 2;
        } else if rest.starts_with('&') {
            let list: Vec<String> = slot_sel.iter().map(|n| quote(n)).collect();
            out.push_str(&list.join(" "));
            consumed = 2;
        } else if rest.starts_with("@!") {
            // List file with the selected names, one per line.
            let p = std::env::temp_dir().join(format!("gm-list-{}.txt", std::process::id()));
            let _ = std::fs::write(&p, slot_sel.join(if cfg!(windows) { "\r\n" } else { "\n" }));
            out.push_str(&p.display().to_string());
            consumed = 3;
        } else if rest.starts_with('#') {
            passive = true;
            consumed = 2;
            i += consumed;
            continue;
        } else if rest.starts_with('^') {
            passive = false;
            consumed = 2;
            i += consumed;
            continue;
        } else if let Some(body) = rest.strip_prefix('?') {
            // !?Title?Default!
            if let Some(q) = body.find('?')
                && let Some(end) = body[q + 1..].find('!')
            {
                let title = &body[..q];
                let def = &body[q + 1..q + 1 + end];
                let mut b = DialogBuilder::new(msg(MsgId::MMenuUserMenu), 60);
                b.text(title.to_string());
                let e = b.edit(def, Some("UserVar"));
                b.separator();
                b.ok_cancel();
                let mut d = b.build();
                d.run(&mut app.ui)?;
                out.push_str(&d.text(e));
                consumed = 1 + 1 + q + 1 + end + 1;
            }
        } else {
            // Bare "!" = name without extension.
            out.push_str(&stem);
        }
        i += consumed;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_menu() {
        // As in Far, submenu items start at column 0; commands are indented.
        let m = parse("A:  First\n    echo 1\n    echo 2\nS: Sub {\n1: Inner\n     ls\n}\nF5: Five\n    x\n");
        assert_eq!(m.len(), 3);
        assert_eq!(m[0].commands, ["echo 1", "echo 2"]);
        let sub = m[1].submenu.as_ref().unwrap();
        assert_eq!(sub[0].label, "Inner");
        assert_eq!(sub[0].commands, ["ls"]);
        assert_eq!(m[2].hotkey, "F5");
    }

    #[test]
    fn placeholders() {
        let line = r#"git commit -m"${{Commit message}}" ${{x}} ${{open"#;
        let f = find_placeholders(line);
        assert_eq!(f.iter().map(|p| p.label.as_str()).collect::<Vec<_>>(), ["Commit message", "x"]);
        let mut v = ["fix: it!".to_string(), String::new()].into_iter();
        assert_eq!(substitute(line, &f, &mut v), r#"git commit -m"fix: it!!"  ${{open"#);
        assert!(find_placeholders("echo }} ${{ no end").is_empty());
    }

    fn choice(label: &str, items: &[&str], on: &[bool], sep: char, multi: bool) -> Field {
        Field::Choice {
            label: label.into(),
            items: items.iter().map(|s| s.to_string()).collect(),
            on: on.to_vec(),
            sep,
            multi,
        }
    }

    #[test]
    fn fields() {
        assert_eq!(parse_field(" msg "), Field::Text { label: "msg".into(), init: String::new() });
        assert_eq!(parse_field("Branch:  main "), Field::Text { label: "Branch".into(), init: "main".into() });
        assert_eq!(parse_field("Model: (*,DDOS,NETINT)"), choice("Model", &["", "DDOS", "NETINT"], &[true, false, false], ',', false));
        assert_eq!(parse_field("F: [a;*b,c; *d]"), choice("F", &["a", "b,c", "d"], &[false, true, true], ';', true));
        assert_eq!(parse_field("F: [ a  *b ]"), choice("F", &["a", "b"], &[false, true], ' ', true));
        assert_eq!(parse_field("F: (*one)"), choice("F", &["one"], &[true], ';', false));
        assert_eq!(parse_field("F: (*a,*b)"), choice("F", &["a", "b"], &[true, false], ',', false));
        assert_eq!(parse_field("F: [a,b"), Field::Text { label: "F".into(), init: "[a,b".into() });
    }
}
