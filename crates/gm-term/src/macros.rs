//! Keyboard macros: the human-readable text format of `macros{N}.txt`.
//!
//! One key per line: a typed character as itself (`W`, `o`, `+`), named keys
//! in capitals (`ENTER`, `SPACE`, `DEL`, `F7`) and combinations with their
//! modifiers (`Shift+DOWN`, `Alt+Ctrl+N`). Reading is case-insensitive for
//! names and modifiers and accepts any modifier order; blank lines and lines
//! that do not name a key are skipped.

use crate::keys::KeyChord;
use crossterm::event::KeyCode;
use std::path::{Path, PathBuf};

/// Macro slots: `Ctrl+Alt+1`…`Ctrl+Alt+9`, `Ctrl+Alt+0`.
pub const SLOTS: u8 = 10;

/// `<dir>/macros{slot}.txt`.
pub fn path(dir: &Path, slot: u8) -> PathBuf {
    dir.join(format!("macros{slot}.txt"))
}

/// The macro-file name of one key: `ENTER`, `Shift+F7`, `Alt+Ctrl+N`, `o`.
/// `None` for keys that cannot be written back (media keys and the like).
pub fn key_name(k: &KeyChord) -> Option<String> {
    let mut s = String::new();
    if k.mods.alt() {
        s.push_str("Alt+");
    }
    if k.mods.ctrl() {
        s.push_str("Ctrl+");
    }
    if k.mods.shift() {
        s.push_str("Shift+");
    }
    let name = match k.code {
        KeyCode::Enter => "ENTER".to_string(),
        KeyCode::Esc => "ESC".to_string(),
        KeyCode::Tab => "TAB".to_string(),
        KeyCode::Backspace => "BACKSPACE".to_string(),
        KeyCode::Delete => "DEL".to_string(),
        KeyCode::Insert => "INS".to_string(),
        KeyCode::Home => "HOME".to_string(),
        KeyCode::End => "END".to_string(),
        KeyCode::PageUp => "PGUP".to_string(),
        KeyCode::PageDown => "PGDN".to_string(),
        KeyCode::Up => "UP".to_string(),
        KeyCode::Down => "DOWN".to_string(),
        KeyCode::Left => "LEFT".to_string(),
        KeyCode::Right => "RIGHT".to_string(),
        KeyCode::F(n) => format!("F{n}"),
        KeyCode::Char(' ') => "SPACE".to_string(),
        KeyCode::Char(c) if c.is_whitespace() || c.is_control() => return None,
        KeyCode::Char(c) if k.mods.ctrl() || k.mods.alt() => c.to_uppercase().collect(),
        KeyCode::Char(c) => c.to_string(),
        _ => return None,
    };
    s.push_str(&name);
    // Only what reads back as the same key is written.
    (KeyChord::parse(&s) == Some(*k)).then_some(s)
}

/// The text of a macro file.
pub fn format(keys: &[KeyChord]) -> String {
    keys.iter().filter_map(key_name).map(|n| n + "\n").collect()
}

/// The keys of a macro file's text.
pub fn parse(text: &str) -> Vec<KeyChord> {
    text.lines().filter(|l| !l.trim().is_empty()).filter_map(KeyChord::parse).collect()
}

/// Reads macro `slot`; `None` when its file is missing or unreadable.
pub fn load(dir: &Path, slot: u8) -> Option<Vec<KeyChord>> {
    std::fs::read_to_string(path(dir, slot)).ok().map(|t| parse(&t))
}

/// Writes macro `slot`.
pub fn save(dir: &Path, slot: u8, keys: &[KeyChord]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(path(dir, slot), format(keys))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Mods;

    #[test]
    fn format_and_parse() {
        let keys = vec![
            KeyChord::plain(KeyCode::F(7)),
            KeyChord::plain(KeyCode::Char('W')),
            KeyChord::plain(KeyCode::Char('o')),
            KeyChord::plain(KeyCode::Enter),
            KeyChord::shift(KeyCode::Down),
            KeyChord::plain(KeyCode::Delete),
            KeyChord::plain(KeyCode::Char(' ')),
            KeyChord::shift(KeyCode::F(7)),
            KeyChord::new(KeyCode::Char('n'), Mods::CTRL_ALT),
            KeyChord::new(KeyCode::Char('a'), Mods::CTRL_SHIFT),
            KeyChord::ctrl(KeyCode::Char('+')),
            KeyChord::plain(KeyCode::Char('+')),
            KeyChord::plain(KeyCode::Char('F')),
            KeyChord::plain(KeyCode::Char('ї')),
            KeyChord::alt(KeyCode::Char(' ')),
        ];
        let text = format(&keys);
        assert_eq!(text, "F7\nW\no\nENTER\nShift+DOWN\nDEL\nSPACE\nShift+F7\nAlt+Ctrl+N\nCtrl+Shift+A\nCtrl++\n+\nF\nї\nAlt+SPACE\n");
        assert_eq!(parse(&text), keys);
        // Hand-written files: any case and modifier order, blank lines.
        assert_eq!(
            parse("enter\n\n  ctrl+alt+n \nshift+down\n"),
            vec![KeyChord::plain(KeyCode::Enter), KeyChord::new(KeyCode::Char('n'), Mods::CTRL_ALT), KeyChord::shift(KeyCode::Down)]
        );
    }
}
