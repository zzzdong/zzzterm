//! Pure key-event -> PTY byte encoding (no Rune UI state touched).

use rune::{Key, KeyEvent};

/// Encodes a Rune key event into terminal byte sequences for the PTY.
/// Pure Cmd (macOS ⌘) chords return `None` so they never leak into the shell; Ctrl chords
/// (including Linux Ctrl which Rune reports as `Key::Command(c)` with `mods.ctrl`) encode as
/// C0 control bytes.
pub fn key_to_bytes(ev: &KeyEvent, app_cursor: bool) -> Option<Vec<u8>> {
    match &ev.key {
        Key::Command(c) => {
            if ev.mods.ctrl {
                Some(vec![control_byte(*c)?])
            } else {
                None
            }
        }
        Key::Text(s) => {
            if ev.mods.ctrl {
                let mut chars = s.chars();
                let first = chars.next()?;
                if let Some(b) = control_byte(first) {
                    return Some(vec![b]);
                }
                return None;
            }
            if ev.mods.cmd {
                return None;
            }
            if ev.mods.alt {
                let mut out = vec![0x1b];
                out.extend_from_slice(s.as_bytes());
                return Some(out);
            }
            Some(s.as_bytes().to_vec())
        }
        Key::Enter => Some(b"\r".to_vec()),
        Key::Backspace => Some(vec![if ev.mods.ctrl { 0x08 } else { 0x7f }]),
        Key::Tab => Some(if ev.mods.shift {
            b"\x1b[Z".to_vec()
        } else {
            b"\t".to_vec()
        }),
        Key::Escape => Some(vec![0x1b]),
        Key::Up => Some(arrow(b'A', app_cursor)),
        Key::Down => Some(arrow(b'B', app_cursor)),
        Key::Right => Some(arrow(b'C', app_cursor)),
        Key::Left => Some(arrow(b'D', app_cursor)),
        Key::Home => Some(b"\x1b[H".to_vec()),
        Key::End => Some(b"\x1b[F".to_vec()),
        Key::Delete => Some(b"\x1b[3~".to_vec()),
        Key::PageUp => Some(b"\x1b[5~".to_vec()),
        Key::PageDown => Some(b"\x1b[6~".to_vec()),
        Key::Function(n) if (1..=4).contains(n) => {
            Some(format!("\x1bO{}", b'P' + (*n - 1)).into_bytes())
        }
        _ => None,
    }
}

fn arrow(letter: u8, app_cursor: bool) -> Vec<u8> {
    if app_cursor {
        vec![0x1b, b'O', letter]
    } else {
        vec![0x1b, b'[', letter]
    }
}

fn control_byte(c: char) -> Option<u8> {
    let c = c.to_ascii_uppercase() as u8;
    match c {
        b'A'..=b'Z' => Some(c - b'@'),
        b'@'..=b'_' => Some(c - b'@'),
        b' ' => Some(0),
        _ => None,
    }
}
