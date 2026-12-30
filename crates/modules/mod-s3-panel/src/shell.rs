//! Commands typed on the command line of an S3 panel: run on the server by
//! its `/_exec` extension. The output is shown as it comes, typed lines are
//! sent to the program, Ctrl+C ends it, Ctrl+D or Ctrl+Z closes its input.

use crate::client::{Client, ExecOutput, other, server_error};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::Duration;
use unicode_width::UnicodeWidthChar;

/// Puts the console in raw mode and back afterwards.
struct RawMode;

impl RawMode {
    fn enable() -> io::Result<RawMode> {
        #[cfg(windows)]
        let _ = crossterm::ansi_support::supports_ansi();
        crossterm::terminal::enable_raw_mode()?;
        Ok(RawMode)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

/// Line ends for a terminal in raw mode: `\n` → `\r\n`. `cr` remembers
/// whether the text before ended with `\r`.
fn raw_lines(s: &str, cr: &mut bool) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        if c == '\n' && !*cr {
            out.push('\r');
        }
        *cr = c == '\r';
        out.push(c);
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
enum Typed {
    /// Text to show on the screen.
    Echo(String),
    /// A finished line (with its end).
    Line(String),
    Eof,
    Interrupt,
}

/// The line being typed.
#[derive(Default)]
struct LineInput {
    line: String,
}

impl LineInput {
    fn key(&mut self, k: &KeyEvent) -> Vec<Typed> {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        match k.code {
            KeyCode::Char('c' | 'C') if ctrl && !alt => vec![Typed::Interrupt],
            KeyCode::Char('d' | 'D' | 'z' | 'Z') if ctrl && !alt => {
                let mut v = Vec::new();
                if !self.line.is_empty() {
                    v.push(Typed::Line(std::mem::take(&mut self.line)));
                }
                v.push(Typed::Eof);
                v
            }
            // AltGr arrives as Ctrl+Alt with the resulting character.
            KeyCode::Char(_) if ctrl != alt => Vec::new(),
            KeyCode::Char(c) => self.text(c.encode_utf8(&mut [0; 4])),
            KeyCode::Tab => self.text("\t"),
            KeyCode::Enter => self.text("\n"),
            KeyCode::Backspace => match self.line.pop() {
                Some(c) => vec![Typed::Echo("\x08 \x08".repeat(c.width().unwrap_or(1)))],
                None => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// Typed or pasted text.
    fn text(&mut self, s: &str) -> Vec<Typed> {
        let mut v = Vec::new();
        for part in s.replace("\r\n", "\n").replace('\r', "\n").split_inclusive('\n') {
            self.line.push_str(part);
            // A tab is echoed as one cell, so that Backspace can remove it.
            v.push(Typed::Echo(part.replace('\t', " ").replace('\n', "\r\n")));
            if part.ends_with('\n') {
                v.push(Typed::Line(std::mem::take(&mut self.line)));
            }
        }
        v
    }
}

/// Sends the lines (`None`: the end of the input) to the program in order.
fn forward(client: &Client, session: &str, input: &Receiver<Option<String>>) {
    for text in input {
        // The program may not have read the previous input yet.
        while let Err(e) = client.exec_input(session, text.as_deref()) {
            if server_error(&e).is_none_or(|e| e.code != "InputNotRead") {
                return;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        if text.is_none() {
            return;
        }
    }
}

/// The exit code as shells show it.
fn exit_text(code: i64) -> Option<String> {
    match code {
        0 => None,
        // Ended by a signal.
        c if c < 0 => Some(format!("[ended by signal {}]", -c)),
        // Windows errors such as 0xC0000005.
        c if c >= 1 << 31 => Some(format!("[exit code {c:#X}]")),
        c => Some(format!("[exit code {c}]")),
    }
}

fn explain(e: io::Error) -> io::Error {
    match server_error(&e).map(|e| e.code.as_str()) {
        Some("NoSuchFolder") => other(format!(
            "{e}\nEmpty folders and names the server's disk cannot store exist only in S3;\ncommands run in folders that contain files."
        )),
        Some("AccessDenied") => other(format!("{e}\nThe command token of the storage (F4 in the list) must be S3_EXEC_TOKEN of the server.")),
        _ => e,
    }
}

/// Runs `line` in the folder `cwd` of the server, connected to the console.
pub fn run(client: &Arc<Client>, cwd: &str, line: &str) -> io::Result<()> {
    let _raw = RawMode::enable()?;
    let (out_tx, out_rx) = channel::<io::Result<ExecOutput>>();
    // The requests wait for output, so they run beside the keyboard.
    let (c, cwd, line) = (client.clone(), cwd.to_string(), line.to_string());
    std::thread::spawn(move || {
        let mut r = c.exec_start(&cwd, &line, 1);
        loop {
            let session = r.as_ref().ok().and_then(|o| o.session.clone());
            if out_tx.send(r).is_err() {
                return;
            }
            let Some(s) = session else { return };
            r = c.exec_output(&s, 2);
        }
    });
    let (in_tx, in_rx) = channel::<Option<String>>();
    let mut in_rx = Some(in_rx);
    let mut session: Option<String> = None;
    let (mut stdout, mut stderr) = (io::stdout(), io::stderr());
    let (mut cr_out, mut cr_err) = (false, false);
    let mut input = LineInput::default();
    let (mut interrupts, mut killed) = (0, false);
    loop {
        match out_rx.recv_timeout(Duration::from_millis(15)) {
            Ok(Ok(o)) => {
                stdout.write_all(raw_lines(&o.stdout, &mut cr_out).as_bytes())?;
                stdout.flush()?;
                stderr.write_all(raw_lines(&o.stderr, &mut cr_err).as_bytes())?;
                stderr.flush()?;
                if o.status == "background" {
                    write!(stderr, "Started in background, process {}\r\n", o.pid.unwrap_or(0))?;
                }
                let Some(s) = o.session else {
                    if let Some(t) = o.exit_code.and_then(exit_text) {
                        write!(stderr, "\r\n{t}\r\n")?;
                    }
                    return Ok(());
                };
                if let Some(rx) = in_rx.take() {
                    let (c, s) = (client.clone(), s.clone());
                    std::thread::spawn(move || forward(&c, &s, &rx));
                }
                session = Some(s);
            }
            Ok(Err(e)) => return Err(explain(e)),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(other("The connection was lost")),
        }
        while event::poll(Duration::ZERO)? {
            let typed = match event::read()? {
                Event::Key(k) if k.kind != KeyEventKind::Release => input.key(&k),
                Event::Paste(s) => input.text(&s),
                _ => Vec::new(),
            };
            for t in typed {
                match t {
                    Typed::Echo(s) => {
                        stdout.write_all(s.as_bytes())?;
                        stdout.flush()?;
                    }
                    Typed::Line(s) => drop(in_tx.send(Some(s))),
                    Typed::Eof => drop(in_tx.send(None)),
                    Typed::Interrupt => {
                        interrupts += 1;
                        write!(stdout, "^C\r\n")?;
                        stdout.flush()?;
                    }
                }
            }
        }
        if interrupts > 0
            && !killed
            && let Some(s) = session.clone()
        {
            killed = true;
            let c = client.clone();
            std::thread::spawn(move || c.exec_kill(&s));
        }
        if interrupts > 1 {
            // The server does not answer: do not wait for it.
            write!(stderr, "[not waiting for the program any more]\r\n")?;
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_ends() {
        let mut cr = false;
        assert_eq!(raw_lines("a\nb\r\nc\r", &mut cr), "a\r\nb\r\nc\r");
        assert_eq!(raw_lines("\nd", &mut cr), "\nd");
    }

    #[test]
    fn typing() {
        let key = |c, m| KeyEvent::new(c, m);
        let none = KeyModifiers::NONE;
        let mut i = LineInput::default();
        assert_eq!(i.key(&key(KeyCode::Char('a'), none)), vec![Typed::Echo("a".into())]);
        assert_eq!(i.key(&key(KeyCode::Char('界'), none)), vec![Typed::Echo("界".into())]);
        assert_eq!(i.key(&key(KeyCode::Backspace, none)), vec![Typed::Echo("\x08 \x08\x08 \x08".into())]);
        assert_eq!(i.key(&key(KeyCode::Char('@'), KeyModifiers::CONTROL | KeyModifiers::ALT)), vec![Typed::Echo("@".into())]);
        assert_eq!(i.key(&key(KeyCode::Enter, none)), vec![Typed::Echo("\r\n".into()), Typed::Line("a@\n".into())]);
        assert_eq!(i.key(&key(KeyCode::Backspace, none)), vec![]);
        assert_eq!(i.key(&key(KeyCode::Char('c'), KeyModifiers::CONTROL)), vec![Typed::Interrupt]);
        assert_eq!(i.key(&key(KeyCode::Char('z'), KeyModifiers::CONTROL)), vec![Typed::Eof]);
        let pasted = i.text("x\r\ny");
        assert_eq!(pasted, vec![Typed::Echo("x\r\n".into()), Typed::Line("x\n".into()), Typed::Echo("y".into())]);
    }

    #[test]
    fn exit_codes() {
        assert_eq!(exit_text(0), None);
        assert_eq!(exit_text(3).unwrap(), "[exit code 3]");
        assert_eq!(exit_text(-9).unwrap(), "[ended by signal 9]");
        assert_eq!(exit_text(0xC000_0005).unwrap(), "[exit code 0xC0000005]");
    }
}
