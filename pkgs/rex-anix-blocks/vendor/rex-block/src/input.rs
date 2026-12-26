//! What a terminal sends when somebody types, as events.

use crate::{Click, Event, Key, Mouse, log};

/// Keeps the start of a sequence whose end has not arrived yet.
#[derive(Default)]
pub struct Input {
    buffer: Vec<u8>,
}

const PASTE: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

impl Input {
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Event> {
        self.buffer.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some((used, event)) = next(&self.buffer) {
            events.extend(event);
            self.buffer.drain(..used);
        }
        events
    }
}

/// The length of the first item and what it means, or nothing when more bytes
/// are needed.
fn next(b: &[u8]) -> Option<(usize, Option<Event>)> {
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    match b {
        [] => None,
        _ if b.starts_with(PASTE) => {
            let end = find(b, PASTE_END)?;
            let pasted = text(&b[PASTE.len()..end]);
            Some((end + PASTE_END.len(), Some(Event::Paste(pasted))))
        }
        [0x1b] => Some((1, Some(key("escape", 0, "")))),
        // Terminal replies to our own queries about images and colors.
        [0x1b, b'_' | b']' | b'P', ..] => {
            let end = find(b, b"\x1b\\")?;
            if b[1] == b'_' {
                log::line(&format!("the terminal says {:?}", text(&b[2..end])));
            }
            Some((end + 2, None))
        }
        [0x1b, b'[', rest @ ..] => {
            let end = rest.iter().position(|c| (0x40..=0x7e).contains(c))?;
            Some((end + 3, csi(&text(&rest[..end]), rest[end])))
        }
        [0x1b, b'O', c, ..] => Some((3, csi("", *c))),
        [0x1b, c, ..] if c.is_ascii_graphic() => {
            let c = char::from(*c);
            Some((2, Some(key(&physical(c), 2, &c.to_string()))))
        }
        [0x1b, ..] => Some((1, Some(key("escape", 0, "")))),
        [c, ..] if c.is_ascii() => Some((1, Some(typed(char::from(*c), 0)))),
        _ => {
            let size = b.iter().skip(1).take_while(|c| *c & 0xc0 == 0x80).count() + 1;
            let wanted = match b[0] {
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                _ => 1,
            };
            if size < wanted && size == b.len() {
                return None;
            }
            let size = size.min(wanted);
            let c = std::str::from_utf8(&b[..size]).ok();
            Some((size, c.map(|c| key("unidentified", 0, c))))
        }
    }
}

/// `0;12;5`: the button with its modifiers, and the cell, counted from 1.
fn mouse(params: &str, down: bool) -> Option<Event> {
    let mut numbers = params.split(';').map(|n| n.parse::<u16>().ok());
    let mut number = || numbers.next().flatten();
    let (button, column, row) = (number()?, number()?, number()?);
    // Bit flags for shift, alt and ctrl.
    let what = match (button & !0b11100, down) {
        (0..=2, false) => Click::Release,
        (0, true) => Click::Left,
        (1, true) => Click::Middle,
        (2, true) => Click::Right,
        (32..=35, true) => Click::Move,
        (64, true) => Click::WheelUp,
        (65, true) => Click::WheelDown,
        _ => return None,
    };
    Some(Event::Mouse(Mouse {
        what,
        column: column.checked_sub(1)?,
        row: row.checked_sub(1)?,
    }))
}

fn csi(params: &str, last: u8) -> Option<Event> {
    if let Some(params) = params.strip_prefix('<') {
        return mouse(params, last == b'M');
    }
    let mut parts = params.split(';').map(|p| p.split(':').next().unwrap_or(""));
    let first = parts.next().and_then(|p| p.parse::<u32>().ok());
    let mods = parts.next().and_then(|p| p.parse::<u32>().ok());
    let action = match params.split(';').nth(1).and_then(|p| p.split(':').nth(1)) {
        Some("2") => "repeat",
        Some("3") => "release",
        _ => "press",
    };
    let act = |event| match event {
        Event::Key(key) => Event::Key(Key {
            action: action.into(),
            ..key
        }),
        other => other,
    };
    let mods = mods.unwrap_or(1).saturating_sub(1);
    let name = match (last, first) {
        (b'I', None) => return Some(Event::Focus(true)),
        (b'O', None) => return Some(Event::Focus(false)),
        (b'A', _) => "arrow_up",
        (b'B', _) => "arrow_down",
        (b'C', _) => "arrow_right",
        (b'D', _) => "arrow_left",
        (b'H', _) | (b'~', Some(1 | 7)) => "home",
        (b'F', _) | (b'~', Some(4 | 8)) => "end",
        (b'Z', _) => return Some(act(key("tab", 1, ""))),
        (b'~', Some(2)) => "insert",
        (b'~', Some(3)) => "delete",
        (b'~', Some(5)) => "page_up",
        (b'~', Some(6)) => "page_down",
        (b'u', Some(code)) => return char::from_u32(code).map(|c| act(typed(c, mods))),
        _ => return None,
    };
    Some(act(key(name, mods, "")))
}

fn typed(c: char, mods: u32) -> Event {
    match c {
        '\r' | '\n' => key("enter", mods, ""),
        '\t' => key("tab", mods, ""),
        '\x1b' => key("escape", mods, ""),
        '\x7f' | '\x08' => key("backspace", mods, ""),
        '\x01'..='\x1a' => {
            let letter = char::from(c as u8 + b'a' - 1);
            key(&physical(letter), mods | 4, "")
        }
        // Shift by itself, and other keys that produce no text.
        c if c.is_control() || ('\u{e000}'..='\u{f8ff}').contains(&c) => {
            key("unidentified", mods, "")
        }
        c => key(&physical(c), mods, &c.to_string()),
    }
}

/// A terminal sends what was typed and not which key it was, so this is a
/// guess that holds for letters and digits.
fn physical(c: char) -> String {
    match c {
        ' ' => "space".into(),
        'a'..='z' | 'A'..='Z' => format!("key_{}", c.to_ascii_lowercase()),
        '0'..='9' => format!("digit_{c}"),
        _ => "unidentified".into(),
    }
}

fn key(name: &str, mods: u32, text: &str) -> Event {
    let mods: Vec<_> = [(1, "shift"), (2, "alt"), (4, "ctrl"), (8, "super")]
        .into_iter()
        .filter(|(bit, _)| mods & bit != 0)
        .map(|(_, name)| name)
        .collect();
    Event::Key(Key {
        key: name.into(),
        mods: mods.join("+"),
        text: text.into(),
        action: "press".into(),
    })
}

fn find(b: &[u8], what: &[u8]) -> Option<usize> {
    b.windows(what.len()).position(|w| w == what)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(bytes: &[u8]) -> Vec<String> {
        let events = Input::default().feed(bytes);
        let name = |e| match e {
            Event::Key(k) => k.name(),
            other => format!("{other:?}"),
        };
        events.into_iter().map(name).collect()
    }

    #[test]
    fn names_keys_as_the_older_server_did() {
        assert_eq!(names(b"k+ "), ["k", "+", " "]);
        assert_eq!(
            names(b"\x1b[A\x1b[1;5C\x1bOB"),
            ["arrow_up", "ctrl+arrow_right", "arrow_down"]
        );
        assert_eq!(names(b"\x03\x1b[99;5u"), ["ctrl+key_c", "ctrl+key_c"]);
        assert_eq!(names(b"\x1b[27u"), ["escape"]);
        assert_eq!(names(b"\x1b"), ["escape"]);
        assert_eq!(names(b"\r\t\x7f"), ["enter", "tab", "backspace"]);
        assert_eq!(names("å日".as_bytes()), ["å", "日"]);
    }

    #[test]
    fn knows_the_mouse() {
        let at = |what, column, row| Event::Mouse(Mouse { what, column, row });
        assert_eq!(
            Input::default()
                .feed(b"\x1b[<0;12;5M\x1b[<0;12;5m\x1b[<65;1;1M\x1b[<16;300;2M\x1b[<35;2;3M"),
            [
                at(Click::Left, 11, 4),
                at(Click::Release, 11, 4),
                at(Click::WheelDown, 0, 0),
                at(Click::Left, 299, 1),
                at(Click::Move, 1, 2),
            ]
        );
        assert_eq!(
            Input::default().feed(b"\x1b[<0;0;0M\x1b[<0;1M\x1b[<99;1;1M"),
            []
        );
    }

    #[test]
    fn waits_for_the_end_of_a_sequence() {
        let mut input = Input::default();
        assert_eq!(input.feed(b"\x1b[200~a\x1b[A"), []);
        assert_eq!(input.feed(b"b\x1b[201~"), [Event::Paste("a\x1b[Ab".into())]);
        assert_eq!(input.feed(&"å".as_bytes()[..1]), []);
        assert_eq!(input.feed(&"å".as_bytes()[1..]).len(), 1);
    }

    #[test]
    fn answers_of_the_terminal_are_not_keys() {
        assert_eq!(names(b"\x1b_Gi=1;OK\x1b\\\x1b[?997;1n"), [""; 0]);
        assert_eq!(Input::default().feed(b"\x1b[I"), [Event::Focus(true)]);
    }

    #[test]
    fn says_when_a_key_is_let_go() {
        let events = Input::default().feed(b"\x1b[120;1:1u\x1b[1;1:2C\x1b[120;1:3u\x1b[1;1:3C");
        let said: Vec<_> = events
            .iter()
            .map(|e| match e {
                Event::Key(k) => (k.name(), k.action.as_str()),
                other => panic!("{other:?}"),
            })
            .collect();
        let (x, right) = ("x".to_owned(), "arrow_right".to_owned());
        assert_eq!(
            said,
            [
                (x.clone(), "press"),
                (right.clone(), "repeat"),
                (x, "release"),
                (right, "release")
            ]
        );
    }

    #[test]
    fn never_stops_on_nonsense() {
        assert_eq!(names(&[0xff, 0xc3, b'x', 0x80]), ["x"]);
    }
}
