//! Command line execution (`execute.cpp`): internal commands, module
//! prefixes and running programs through the user's shell.
//!
//! Programs run with the terminal restored to normal mode (the "user
//! screen"); their output stays visible with Ctrl+O, like in Far.

use crate::app::App;
use crate::module::Ctx;
use gm_i18n::{MsgId, msg};
use gm_panels::PanelKind;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Expands `~`, `%VAR%` (Windows) and `$VAR` / `${VAR}` (Unix).
pub fn expand_env(s: &str) -> String {
    let mut s = s.to_string();
    if let Some(rest) = s.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with(['/', '\\']))
        && let Some(h) = gm_platform::drives::home_dir()
    {
        s = format!("{}{rest}", h.display());
    }
    if cfg!(windows) {
        let mut out = String::new();
        let mut rest = s.as_str();
        while let Some(i) = rest.find('%') {
            out.push_str(&rest[..i]);
            let after = &rest[i + 1..];
            match after.find('%') {
                Some(j) => {
                    let name = &after[..j];
                    match std::env::var(name) {
                        Ok(v) if !name.is_empty() => out.push_str(&v),
                        _ => {
                            out.push('%');
                            out.push_str(name);
                            out.push('%');
                        }
                    }
                    rest = &after[j + 1..];
                }
                None => {
                    out.push('%');
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        out
    } else {
        let mut out = String::new();
        let chars: Vec<char> = s.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] == '$' && i + 1 < chars.len() {
                let (name, len) = if chars[i + 1] == '{' {
                    let end = chars[i + 2..].iter().position(|&c| c == '}').map(|p| p + i + 2);
                    match end {
                        Some(e) => (chars[i + 2..e].iter().collect::<String>(), e + 1 - i),
                        None => (String::new(), 1),
                    }
                } else {
                    let n: String = chars[i + 1..].iter().take_while(|c| c.is_alphanumeric() || **c == '_').collect();
                    let l = n.chars().count() + 1;
                    (n, l)
                };
                if !name.is_empty() {
                    out.push_str(&std::env::var(&name).unwrap_or_default());
                    i += len;
                    continue;
                }
            }
            out.push(chars[i]);
            i += 1;
        }
        out
    }
}

fn unquote(s: &str) -> &str {
    let s = s.trim();
    s.strip_prefix('"').and_then(|r| r.strip_suffix('"')).unwrap_or(s)
}

/// Changes the active panel folder (`cd` on the command line).
pub fn change_dir(app: &mut App, arg: &str) -> bool {
    let arg = expand_env(unquote(arg));
    let base = app.work_dir();
    let target = if arg.is_empty() {
        if cfg!(windows) {
            // "cd" alone prints the folder in cmd; in gm it is a no-op.
            return true;
        }
        gm_platform::drives::home_dir().unwrap_or(base)
    } else if arg == "-" {
        match app.dir_stack.last() {
            Some(p) => p.clone(),
            None => return true,
        }
    } else {
        let p = PathBuf::from(&arg);
        if p.is_absolute() {
            p
        } else if cfg!(windows) && (arg.starts_with('\\') || arg.starts_with('/')) {
            gm_platform::drives::volume_root(&base).join(&arg[1..])
        } else {
            base.join(p)
        }
    };
    let target = gm_vfs::local::normalize(&target);
    let slot = app.active();
    slot.kind = PanelKind::Files;
    match slot.files.set_local_dir(target.clone()) {
        Ok(()) => {
            app.dir_changed();
            true
        }
        Err(e) => {
            gm_ui::message::error(&mut app.ui, msg(MsgId::MError), &format!("{}\n{e}", target.display()));
            false
        }
    }
}

/// Executes a command line typed by the user (or produced by menus).
pub fn execute_line(app: &mut App, line: &str) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    if app.settings.system.save_history {
        app.db.add_history("cmd", line, "");
    }
    // gm:config / gm:about
    let lower = line.to_lowercase();
    if lower == "gm:config" {
        crate::options::config_editor(app);
        return;
    }
    if lower == "gm:about" {
        crate::menus::about_window(app);
        return;
    }
    // Module prefixes: "prefix:argument" (a single letter before ':' is a drive).
    if let Some((prefix, arg)) = line.split_once(':')
        && prefix.len() > 1
        && prefix.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        let p = prefix.to_lowercase();
        if let Some(mi) = app.modules.iter().position(|m| m.prefixes().iter().any(|x| *x == p)) {
            let modules = std::mem::take(&mut app.modules);
            let (handled, actions) = {
                let (a, b) = if app.active_left { (&mut app.left, &mut app.right) } else { (&mut app.right, &mut app.left) };
                let mut ctx = Ctx { ui: &mut app.ui, active: &mut a.files, passive: &mut b.files, settings: &app.settings, actions: Vec::new() };
                let h = modules[mi].open_prefix(&mut ctx, &p, arg.trim());
                (h, ctx.actions)
            };
            app.modules = modules;
            crate::commands::apply_actions(app, actions);
            if handled {
                app.dir_changed();
                return;
            }
        }
    }
    // A database panel: the line is SQL, its output opens in the editor.
    if !app.active().files.is_local() {
        let bg = app.ui.term.last_frame().clone();
        let title = app.active().files.provider().title();
        gm_ui::message::draw_box(&mut app.ui, &bg, &title, &[gm_text::truncate_left(line, 60)]);
        let r = app.active().files.provider_mut().execute_to_file(line);
        if let Some(r) = r {
            match r {
                Ok(f) => crate::remote::open(app, f, true),
                Err(e) => gm_ui::message::error(&mut app.ui, &title, &format!("{line}
{e}")),
            }
            app.refresh_panels();
            return;
        }
    }
    // A remote panel (SSH): commands run on the remote machine.
    if app.active().files.provider().can_execute() {
        run_remote(app, line);
        return;
    }
    // Internal commands.
    let (word, rest) = gm_platform::shell::split_program(line);
    let w = word.to_lowercase();
    if w == "cd" || w == "chdir" {
        // cmd.exe's "/d" switch is implied.
        let arg = rest.strip_prefix("/d ").or_else(|| rest.strip_prefix("/D ")).unwrap_or(rest);
        change_dir(app, arg);
        return;
    }
    if w.starts_with("cd..") || w.starts_with("cd\\") || w.starts_with("cd/") {
        // "cd.." and "cd\" without a space.
        change_dir(app, &line[2..]);
        return;
    }
    if cfg!(windows) && line.len() == 2 && line.ends_with(':') && line.as_bytes()[0].is_ascii_alphabetic() {
        change_dir(app, &format!("{line}\\"));
        return;
    }
    match w.as_str() {
        "pushd" => {
            let cur = app.work_dir();
            if change_dir(app, rest) {
                app.dir_stack.push(cur);
            }
            return;
        }
        "popd" => {
            if let Some(d) = app.dir_stack.pop() {
                change_dir(app, &d.display().to_string());
            }
            return;
        }
        "exit" if rest.is_empty() => {
            app.quit = true;
            return;
        }
        "cls" | "clear" if rest.is_empty() => return,
        _ => {}
    }
    run_external(app, line);
}

/// Server execution mode (`gm --client=<file>`): adds `line` to the queue
/// file instead of running it, like `gm --client-push=<file> <line>`.
/// Returns false (and does nothing) when the mode is off.
pub fn queue_instead(app: &mut App, line: &str) -> bool {
    let Some(path) = app.server_queue.clone() else { return false };
    if let Err(e) = crate::queue::push(&path, line) {
        gm_ui::message::error(&mut app.ui, msg(MsgId::MError), &format!("{}\n{line}\n{e}", path.display()));
    }
    true
}

/// The shell command line that opens `path` with the associated
/// application (what `open_with_system` does), for the queue.
pub fn open_line(path: &Path) -> String {
    let p = gm_platform::shell::quote(&path.display().to_string());
    if cfg!(windows) {
        // `start` takes the first quoted argument as the window title.
        format!("start \"\" \"{}\"", path.display())
    } else if cfg!(target_os = "macos") {
        format!("open {p}")
    } else {
        format!("xdg-open {p}")
    }
}

/// Opens `path` with the associated application, or queues the command
/// for it in server execution mode.
pub fn open_with_system(app: &mut App, path: &Path) -> std::io::Result<()> {
    if queue_instead(app, &open_line(path)) {
        return Ok(());
    }
    gm_platform::shell::open_with_system(path)
}

/// `line` prefixed with a `cd` to `dir`, so the server (which runs commands
/// in its own folder) runs it where gm would have.
pub fn in_dir_line(dir: &Path, line: &str) -> String {
    if cfg!(windows) {
        // "/d" also switches the drive.
        format!("cd /d \"{}\" && {line}", dir.display())
    } else {
        format!("cd {} && {line}", gm_platform::shell::quote(&dir.display().to_string()))
    }
}

/// How F11 (show and log) / Shift+F11 (log, show only errors) run programs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogMode {
    Show,
    Quiet,
}

/// F11 / Shift+F11: the same as Enter (runs the command line, or the item
/// under the cursor), but a program started by it has its output logged.
pub fn enter_logged(app: &mut App, mode: LogMode) {
    app.log_mode = Some(mode);
    if app.cmdline.is_empty() {
        crate::commands::enter(app, false);
    } else {
        app.run_cmdline();
    }
    app.log_mode = None;
}

/// Ctrl+Alt+Enter: runs the program Enter would run (the command line, or
/// the file under the cursor) in a new terminal window, in the panel's
/// folder. Does nothing when Enter would not run a local program (a folder,
/// an archive, an internal command, a remote panel) or no terminal can be
/// started.
///
/// Ctrl+Alt+Shift+Enter (`admin`): the same, with administrator rights
/// (the UAC prompt on Windows, `sudo` elsewhere); cancelling the prompt
/// changes nothing.
pub fn enter_in_new_terminal(app: &mut App, admin: bool) {
    let typed = app.cmdline.text().trim().to_string();
    let line = if typed.is_empty() {
        match crate::commands::enter_command(app) {
            Some(l) => l.trim().to_string(),
            None => return,
        }
    } else {
        typed.clone()
    };
    if line.is_empty() || !runs_external(app, &line) {
        return;
    }
    let dir = app.work_dir();
    if gm_platform::instance::run_in_new_terminal(&line, &dir, admin).is_err() {
        return;
    }
    if !typed.is_empty() {
        if app.settings.system.save_history {
            app.db.add_history("cmd", &typed, "");
        }
        app.cmdline.set_text("");
        app.cmd_hist_pos = None;
    }
}

/// Whether `execute_line` would run `line` as a local program through the
/// shell (not as an internal command, a module prefix or in a non-local panel).
fn runs_external(app: &App, line: &str) -> bool {
    let lower = line.to_lowercase();
    if lower == "gm:config" || lower == "gm:about" {
        return false;
    }
    if let Some((prefix, _)) = line.split_once(':')
        && prefix.len() > 1
        && prefix.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        let p = prefix.to_lowercase();
        if app.modules.iter().any(|m| m.prefixes().iter().any(|x| *x == p)) {
            return false;
        }
    }
    let files = if app.active_left { &app.left.files } else { &app.right.files };
    if !files.is_local() || files.provider().can_execute() {
        return false;
    }
    let (word, rest) = gm_platform::shell::split_program(line);
    let w = word.to_lowercase();
    if w == "cd" || w == "chdir" || w.starts_with("cd..") || w.starts_with("cd\\") || w.starts_with("cd/") {
        return false;
    }
    if cfg!(windows) && line.len() == 2 && line.ends_with(':') && line.as_bytes()[0].is_ascii_alphabetic() {
        return false;
    }
    match w.as_str() {
        "pushd" | "popd" => false,
        "exit" | "cls" | "clear" => !rest.is_empty(),
        _ => true,
    }
}

/// A new log file in the temporary folder.
fn log_file_path() -> PathBuf {
    let stamp = jiff::Zoned::now().strftime("%Y%m%d-%H%M%S").to_string();
    let dir = std::env::temp_dir();
    let mut path = dir.join(format!("gm-log-{stamp}.md"));
    let mut n = 1;
    while path.exists() {
        n += 1;
        path = dir.join(format!("gm-log-{stamp}-{n}.md"));
    }
    path
}

/// Runs `line` with its output logged; tells the user where the log is.
fn run_logged(line: &str, dir: &Path, prompt: &str, mode: LogMode) -> std::io::Result<()> {
    let path = log_file_path();
    let file = std::fs::File::create(&path)?;
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{} {}", msg(MsgId::MLogStarted), path.display());
    let _ = out.flush();
    gm_platform::capture::run_logged(line, dir, file, prompt, mode == LogMode::Quiet).map(|_| ())
}

/// Runs a program through the shell on the user screen.
pub fn run_external(app: &mut App, line: &str) {
    let dir = app.work_dir();
    if app.server_queue.is_some() && queue_instead(app, &in_dir_line(&dir, line)) {
        return;
    }
    if app.ui.term.suspend().is_err() {
        return;
    }
    let mut out = std::io::stdout();
    let prompt = format!("{}>{line}", dir.display());
    let _ = writeln!(out, "{prompt}");
    let _ = out.flush();
    let r = match app.log_mode.take() {
        Some(mode) => run_logged(line, &dir, &prompt, mode),
        None => gm_platform::shell::run_in_shell(line, &dir).map(|_| ()),
    };
    let _ = out.flush();
    let _ = app.ui.term.resume();
    if let Err(e) = r {
        gm_ui::message::error(&mut app.ui, msg(MsgId::MError), &format!("{}\n{line}\n{e}", msg(MsgId::MCannotExecute)));
    }
    app.refresh_panels();
}

/// Runs a command line on the machine of the active remote panel (SSH),
/// in the panel's folder. `cd` changes the panel's folder instead.
pub fn run_remote(app: &mut App, line: &str) {
    let (word, rest) = gm_platform::shell::split_program(line);
    if word == "cd" && !rest.contains([';', '&', '|', '`', '$', '>', '<']) {
        let arg = rest.trim();
        let unq = |q: char| arg.strip_prefix(q).and_then(|a| a.strip_suffix(q));
        let arg = unq('"').or_else(|| unq('\'')).unwrap_or(arg);
        let arg = if arg.is_empty() { "~" } else { arg };
        let r = app.active().files.cd(arg);
        if let Err(e) = r {
            let title = app.active().files.provider().title();
            gm_ui::message::error(&mut app.ui, &title, &format!("{arg}\n{e}"));
        }
        app.dir_changed();
        return;
    }
    let prompt = app.active().files.display_dir();
    if app.ui.term.suspend().is_err() {
        return;
    }
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{prompt}>{line}");
    let _ = out.flush();
    let r = app.active().files.provider_mut().execute(line);
    let _ = out.flush();
    let _ = app.ui.term.resume();
    if let Err(e) = r {
        let title = app.active().files.provider().title();
        gm_ui::message::error(&mut app.ui, &title, &format!("{}\n{line}\n{e}", msg(MsgId::MCannotExecute)));
    }
    app.refresh_panels();
}

#[allow(dead_code)]
fn is_dir(p: &Path) -> bool {
    p.is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_expansion() {
        // SAFETY of set_var: tests in this module do not run other threads that read the env.
        let home = gm_platform::drives::home_dir().unwrap();
        assert_eq!(expand_env("~"), home.display().to_string());
        if cfg!(windows) {
            assert_eq!(expand_env("%NO_SUCH_VAR_GM%"), "%NO_SUCH_VAR_GM%");
            let p = std::env::var("PATH").unwrap();
            assert_eq!(expand_env("%PATH%"), p);
        } else {
            assert_eq!(expand_env("$NO_SUCH_VAR_GM/x"), "/x");
        }
        assert_eq!(unquote("\"a b\""), "a b");
    }

    #[test]
    fn in_dir_line_for_queue() {
        if cfg!(windows) {
            assert_eq!(in_dir_line(Path::new(r"D:\My Projects\a"), "cargo build"), r#"cd /d "D:\My Projects\a" && cargo build"#);
        } else {
            assert_eq!(in_dir_line(Path::new("/home/u/my dir"), "make"), "cd '/home/u/my dir' && make");
            assert_eq!(in_dir_line(Path::new("/tmp"), "./run"), "cd /tmp && ./run");
        }
    }

    #[test]
    fn open_line_for_queue() {
        if cfg!(windows) {
            assert_eq!(open_line(Path::new(r"C:\My Docs\a.txt")), r#"start "" "C:\My Docs\a.txt""#);
        } else if cfg!(target_os = "macos") {
            assert_eq!(open_line(Path::new("/tmp/my file.txt")), "open '/tmp/my file.txt'");
        } else {
            assert_eq!(open_line(Path::new("/tmp/my file.txt")), "xdg-open '/tmp/my file.txt'");
        }
    }
}
