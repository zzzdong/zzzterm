//! Pure key-event -> PTY byte encoding (no Rune UI state touched).

use rune::{Key, KeyEvent, Mods};

/// Returns the xterm modifier parameter (1 = none, 2 = Shift, 3 = Alt, ...).
fn modifier_param(mods: Mods) -> u8 {
    1 + u8::from(mods.shift)
        + 2 * u8::from(mods.alt)
        + 4 * u8::from(mods.ctrl)
        + 8 * u8::from(mods.cmd)
}

/// Wraps a control sequence with an Alt prefix when the Alt modifier is held.
fn with_alt(bytes: Vec<u8>, alt: bool) -> Vec<u8> {
    if alt {
        let mut out = Vec::with_capacity(bytes.len() + 1);
        out.push(0x1b);
        out.extend_from_slice(&bytes);
        out
    } else {
        bytes
    }
}

/// Encodes a Rune key event into terminal byte sequences for the PTY.
/// Pure Cmd (macOS ⌘) chords return `None` so they never leak into the shell; Ctrl chords
/// (including Linux Ctrl which Rune reports as `Key::Command(c)` with `mods.ctrl`) encode as
/// C0 control bytes.
pub fn key_to_bytes(ev: &KeyEvent, app_cursor: bool) -> Option<Vec<u8>> {
    let mods = ev.mods;
    // AltGr is reported as Ctrl+Alt+Cmd on Windows/Linux; its `Key::Text` is the
    // produced glyph and must not be decoded as a Ctrl chord.
    let altgr = mods.ctrl && mods.alt && mods.cmd;
    match &ev.key {
        Key::Command(c) => {
            if altgr || mods.cmd {
                return None;
            }
            if mods.ctrl {
                let b = control_byte(*c)?;
                return Some(with_alt(vec![b], mods.alt));
            }
            None
        }
        Key::Text(s) => {
            if altgr {
                return Some(s.as_bytes().to_vec());
            }
            if mods.cmd {
                return None;
            }
            if mods.ctrl {
                let first = s.chars().next()?;
                let b = control_byte(first)?;
                return Some(with_alt(vec![b], mods.alt));
            }
            if mods.alt {
                let mut out = vec![0x1b];
                out.extend_from_slice(s.as_bytes());
                return Some(out);
            }
            Some(s.as_bytes().to_vec())
        }
        Key::Enter => Some(with_alt(
            if mods.ctrl { vec![0x0a] } else { vec![b'\r'] },
            mods.alt,
        )),
        Key::Backspace => Some(with_alt(
            vec![if mods.ctrl { 0x08 } else { 0x7f }],
            mods.alt,
        )),
        Key::Tab => Some(if mods.shift {
            b"\x1b[Z".to_vec()
        } else {
            b"\t".to_vec()
        }),
        Key::Escape => Some(vec![0x1b]),
        Key::Up => Some(arrow(b'A', app_cursor, mods)),
        Key::Down => Some(arrow(b'B', app_cursor, mods)),
        Key::Right => Some(arrow(b'C', app_cursor, mods)),
        Key::Left => Some(arrow(b'D', app_cursor, mods)),
        Key::Home => Some(modified_csi(b'H', mods, "\x1b[H")),
        Key::End => Some(modified_csi(b'F', mods, "\x1b[F")),
        Key::Delete => Some(modified_csi(b'~', mods, "\x1b[3~")),
        Key::PageUp => Some(modified_csi(b'~', mods, "\x1b[5~")),
        Key::PageDown => Some(modified_csi(b'~', mods, "\x1b[6~")),
        Key::Function(n) if (1..=12).contains(n) => {
            let base: &[u8] = match n {
                1 => b"\x1bOP",
                2 => b"\x1bOQ",
                3 => b"\x1bOR",
                4 => b"\x1bOS",
                5 => b"\x1b[15~",
                6 => b"\x1b[17~",
                7 => b"\x1b[18~",
                8 => b"\x1b[19~",
                9 => b"\x1b[20~",
                10 => b"\x1b[21~",
                11 => b"\x1b[23~",
                12 => b"\x1b[24~",
                _ => return None,
            };
            let mut out = base.to_vec();
            if mods.alt {
                out.insert(0, 0x1b);
            }
            Some(out)
        }
        _ => None,
    }
}

fn arrow(letter: u8, app_cursor: bool, mods: Mods) -> Vec<u8> {
    if mods.shift || mods.alt || mods.ctrl || mods.cmd {
        let param = modifier_param(mods);
        format!("\x1b[1;{param}{}", letter as char).into_bytes()
    } else if app_cursor {
        vec![0x1b, b'O', letter]
    } else {
        vec![0x1b, b'[', letter]
    }
}

fn modified_csi(final_byte: u8, mods: Mods, base: &str) -> Vec<u8> {
    if mods.shift || mods.alt || mods.ctrl || mods.cmd {
        let param = modifier_param(mods);
        let number = match final_byte {
            b'~' => base
                .trim_start_matches("\x1b[")
                .trim_end_matches('~')
                .to_string(),
            _ => "1".to_string(),
        };
        format!("\x1b[{number};{param}{}", final_byte as char).into_bytes()
    } else {
        base.as_bytes().to_vec()
    }
}

fn control_byte(c: char) -> Option<u8> {
    if !c.is_ascii() {
        return None;
    }
    let c = c.to_ascii_uppercase() as u8;
    match c {
        b'A'..=b'Z' => Some(c - b'@'),
        b'@'..=b'_' => Some(c - b'@'),
        b' ' => Some(0),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_non_ascii_does_not_emit_control_byte() {
        let ev = KeyEvent {
            key: Key::Text("Ł".into()),
            mods: Mods {
                ctrl: true,
                ..Mods::default()
            },
        };
        assert_eq!(key_to_bytes(&ev, false), None);
    }

    #[test]
    fn function_keys_f1_to_f12_are_encoded() {
        for n in 1..=12 {
            let ev = KeyEvent {
                key: Key::Function(n),
                mods: Mods::default(),
            };
            assert!(key_to_bytes(&ev, false).is_some_and(|b| b.starts_with(b"\x1b")));
        }
    }
}
