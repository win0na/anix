//! Input and other events that a block can receive.

use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Key(Key),
    Paste(String),
    Focus(bool),
    /// Requires [`Spec::mouse`](crate::Spec::mouse) and Rex 1.1. Rex 1.0 sends
    /// `mouse` and `wheel` as `Other`.
    Mouse(Mouse),
    /// The block became visible or hidden. Rex keeps a closed pane alive for a few
    /// minutes so that the user can undo the close, so stop sound and other
    /// background work when the block is hidden. Rex does not report closed panes by
    /// itself; enable that with [`Spec::closing`](crate::Spec::closing). Requires
    /// Rex 1.1.
    Shown(bool),
    /// The user closed the pane, or undid that. Unlike [`Shown`](Self::Shown), which
    /// follows, it is not sent when the user only switches to another tab, so use it for
    /// a block that should go on in the background. Requires
    /// [`Spec::closing`](crate::Spec::closing).
    Closed(bool),
    /// An event from another block in the same session, such as a terminal's
    /// `process_changed`. A block does not receive its own events.
    Sibling(Sibling),
    /// Any other event, exactly as the server sent it: `mouse`, `wheel`,
    /// `session_view_changed`, `client_connected`, `block_closed` and so on.
    Other {
        kind: String,
        payload: Value,
    },
}

/// Cell positions start at 0 in the top left corner of the block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mouse {
    pub what: Click,
    pub column: u16,
    pub row: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    Left,
    Middle,
    Right,
    /// A mouse button was released.
    Release,
    WheelUp,
    WheelDown,
    /// The mouse moved to another cell. Requires
    /// [`Spec::mouse_movement`](crate::Spec::mouse_movement).
    Move,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Key {
    /// The physical key, such as `key_a` or `arrow_up`.
    pub key: String,
    /// Modifiers joined with `+`, such as `shift+ctrl`.
    pub mods: String,
    /// The text produced by the key in the user's keyboard layout.
    pub text: String,
    /// `press`, `repeat` or `release`.
    pub action: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Sibling {
    pub block_id: String,
    #[serde(default)]
    pub creator_name: String,
    pub name: String,
    #[serde(default)]
    pub payload: Value,
}

impl Key {
    pub fn is_down(&self) -> bool {
        self.action != "release"
    }

    /// The typed text if there is any, otherwise the key name with its modifiers:
    /// `+`, `q`, `arrow_up`, `ctrl+key_c`.
    pub fn name(&self) -> String {
        let mods: Vec<_> = self
            .mods
            .split('+')
            .filter(|m| matches!(*m, "shift" | "ctrl" | "alt" | "super"))
            .collect();
        let types = !self.text.is_empty() && !self.text.chars().any(char::is_control);
        if types && !mods.contains(&"ctrl") && !mods.contains(&"super") {
            return self.text.clone();
        }
        mods.into_iter()
            .chain([self.key.as_str()])
            .collect::<Vec<_>>()
            .join("+")
    }
}

impl Event {
    pub fn parse(event: &Value) -> Self {
        let kind = event["type"].as_str().unwrap_or_default();
        let payload = event["payload"].clone();
        let parsed = match kind {
            "key" => serde_json::from_value(payload.clone()).ok().map(Self::Key),
            "paste" => payload["text"].as_str().map(|t| Self::Paste(t.into())),
            "focus" => payload["action"].as_str().map(|a| Self::Focus(a == "in")),
            "block_event" => serde_json::from_value(payload.clone())
                .ok()
                .map(Self::Sibling),
            _ => None,
        };
        parsed.unwrap_or_else(|| Self::Other {
            kind: kind.into(),
            payload,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(key: &str, mods: &str, text: &str) -> String {
        Key {
            key: key.into(),
            mods: mods.into(),
            text: text.into(),
            action: "press".into(),
        }
        .name()
    }

    #[test]
    fn names_keys_by_what_they_type() {
        assert_eq!(key("minus", "", "+"), "+");
        assert_eq!(key("key_a", "shift", "A"), "A");
        assert_eq!(key("digit_7", "alt", "|"), "|");
        assert_eq!(key("arrow_up", "", ""), "arrow_up");
        assert_eq!(key("key_c", "ctrl", "c"), "ctrl+key_c");
        assert_eq!(key("enter", "", "\r"), "enter");
        assert_eq!(key("tab", "shift+num_lock", ""), "shift+tab");
    }

    #[test]
    fn parses_events_from_a_trace() {
        let e = json!({"type":"key","payload":{"key":"key_a","mods":"","consumed_mods":"",
            "text":"a","unshifted_codepoint":0,"composing":false,"action":"press"}});
        let Event::Key(k) = Event::parse(&e) else {
            panic!("not a key");
        };
        assert!(k.is_down());
        assert_eq!(k.name(), "a");

        assert_eq!(
            Event::parse(&json!({"type":"focus","payload":{"action":"out"}})),
            Event::Focus(false)
        );
        assert_eq!(
            Event::parse(&json!({"type":"paste","payload":{"text":"hi"}})),
            Event::Paste("hi".into())
        );
        let e = json!({"type":"block_event","payload":{"block_id":"block:1",
            "creator_name":"com.superlogical.terminal","name":"child_exited",
            "payload":{"exit_code":0}}});
        let Event::Sibling(s) = Event::parse(&e) else {
            panic!("not a sibling's event");
        };
        assert_eq!(
            (s.name.as_str(), &s.payload["exit_code"]),
            ("child_exited", &json!(0))
        );
    }

    #[test]
    fn keeps_what_it_does_not_know() {
        let e = json!({"type":"session_view_changed","payload":{}});
        assert_eq!(
            Event::parse(&e),
            Event::Other {
                kind: "session_view_changed".into(),
                payload: json!({})
            }
        );
        let odd = json!({"type":"paste","payload":{"no":"text"}});
        assert!(matches!(Event::parse(&odd), Event::Other { .. }));
    }
}
