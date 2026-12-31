//! Translates key presses into the byte sequences xterm would send.

use alacritty_terminal::term::TermMode;
use gpui::Keystroke;

/// Returns `None` for plain text, which arrives through the input handler
/// instead so that dead keys and input methods work.
pub fn encode(keystroke: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let m = &keystroke.modifiers;
    if m.platform {
        return None;
    }
    let modifier = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.control as u8;
    let key = keystroke.key.as_str();

    let with_alt = |bytes: &[u8]| {
        let mut out = if m.alt { vec![0x1b] } else { vec![] };
        out.extend_from_slice(bytes);
        Some(out)
    };
    // CSI/SS3 sequences ending in a letter: arrows, home, end, F1-F4.
    let letter = |c: char, ss3: bool| {
        Some(
            match (modifier, ss3) {
                (1, true) => format!("\x1bO{c}"),
                (1, false) => format!("\x1b[{c}"),
                _ => format!("\x1b[1;{modifier}{c}"),
            }
            .into_bytes(),
        )
    };
    let tilde = |n: u8| {
        Some(
            match modifier {
                1 => format!("\x1b[{n}~"),
                _ => format!("\x1b[{n};{modifier}~"),
            }
            .into_bytes(),
        )
    };
    let app_cursor = mode.contains(TermMode::APP_CURSOR);

    match key {
        "enter" => with_alt(b"\r"),
        "escape" => with_alt(b"\x1b"),
        "backspace" => with_alt(if m.control { b"\x08" } else { b"\x7f" }),
        // Switches tabs.
        "tab" if m.control => None,
        "tab" if m.shift => Some(b"\x1b[Z".to_vec()),
        "tab" => with_alt(b"\t"),
        "up" => letter('A', app_cursor),
        "down" => letter('B', app_cursor),
        "right" => letter('C', app_cursor),
        "left" => letter('D', app_cursor),
        "home" => letter('H', app_cursor),
        "end" => letter('F', app_cursor),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" => letter('P', true),
        "f2" => letter('Q', true),
        "f3" => letter('R', true),
        "f4" => letter('S', true),
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        _ if m.control => with_alt(&[control_byte(key)?]),
        // On macOS, Option types characters (needed for @, #, { on many layouts).
        _ if m.alt && !cfg!(target_os = "macos") => {
            let text = if key == "space" { " ".into() } else { key.to_string() };
            let text = if m.shift { text.to_uppercase() } else { text };
            with_alt(text.as_bytes())
        }
        _ => None,
    }
}

fn control_byte(key: &str) -> Option<u8> {
    if key == "space" {
        return Some(0);
    }
    let &[c] = key.as_bytes() else { return None };
    match c.to_ascii_uppercase() {
        c @ b'@'..=b'_' => Some(c & 0x1f),
        b'2' => Some(0),
        b'/' | b'-' => Some(0x1f),
        b'?' => Some(0x7f),
        _ => None,
    }
}

/// Prepares clipboard text for the remote side.
pub fn encode_paste(text: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        // Without ESC, pasted text cannot fake the end-of-paste marker.
        let text = text.replace('\x1b', "");
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(key: &'static str, mode: TermMode) -> Option<String> {
        encode(&Keystroke::parse(key).unwrap(), mode).map(|b| String::from_utf8(b).unwrap())
    }

    #[test]
    fn encodes_keys() {
        let none = TermMode::NONE;
        for (key, want) in [
            ("ctrl-c", "\x03"),
            ("ctrl-space", "\0"),
            ("ctrl-[", "\x1b"),
            ("enter", "\r"),
            ("backspace", "\x7f"),
            ("shift-tab", "\x1b[Z"),
            ("up", "\x1b[A"),
            ("ctrl-right", "\x1b[1;5C"),
            ("delete", "\x1b[3~"),
            ("f1", "\x1bOP"),
            ("f5", "\x1b[15~"),
        ] {
            assert_eq!(enc(key, none).as_deref(), Some(want), "{key}");
        }
        assert_eq!(enc("up", TermMode::APP_CURSOR).as_deref(), Some("\x1bOA"));
        assert_eq!(enc("a", none), None);
        assert_eq!(enc("cmd-c", none), None);
    }

    #[test]
    fn paste_cannot_escape_brackets() {
        let out = encode_paste("a\x1b[201~rm\n", TermMode::BRACKETED_PASTE);
        assert_eq!(out, b"\x1b[200~a[201~rm\n\x1b[201~");
        assert_eq!(encode_paste("a\r\nb\n", TermMode::NONE), b"a\rb\r");
    }
}
