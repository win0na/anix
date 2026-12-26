//! Messages on the control connection, `rex.control.v1`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Error;

pub const PROTOCOL: &str = "rex.control.v1";
pub const MAX_MESSAGE_BYTES: usize = 1 << 20;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Incoming {
    Hello {
        #[serde(default)]
        api_revision: u32,
    },
    Request(Request),
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
pub struct Request {
    pub id: String,
    pub method: String,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Outgoing {
    Welcome {
        protocol: &'static str,
        limits: Limits,
        client: Client,
    },
    Response {
        id: String,
        #[serde(flatten)]
        reply: Reply,
    },
    Event {
        payload: Notice,
    },
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Limits {
    pub max_message_bytes: usize,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Client {
    pub id: &'static str,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Payload(Value),
    Error(Error),
}

/// Messages that a plugin can send without a request.
#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum Notice {
    BlockEvent {
        block_id: String,
        name: String,
        payload: Value,
    },
}

impl Outgoing {
    pub fn welcome() -> Self {
        Self::Welcome {
            protocol: PROTOCOL,
            limits: Limits {
                max_message_bytes: MAX_MESSAGE_BYTES,
            },
            client: Client {
                id: "client:00000000-0000-4000-8000-000000000001",
            },
        }
    }

    pub fn response(id: String, result: Result<Value, Error>) -> Self {
        Self::Response {
            id,
            reply: match result {
                Ok(v) => Reply::Payload(v),
                Err(e) => Reply::Error(e),
            },
        }
    }

    pub fn event(block_id: &str, name: &str, payload: Value) -> Self {
        Self::Event {
            payload: Notice::BlockEvent {
                block_id: block_id.into(),
                name: name.into(),
                payload,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn value(o: &Outgoing) -> Value {
        serde_json::to_value(o).unwrap()
    }

    #[test]
    fn reads_what_the_server_sent() {
        let hello = r#"{"type":"hello","api_revision":31}"#;
        assert!(matches!(
            serde_json::from_str(hello).unwrap(),
            Incoming::Hello { api_revision: 31 }
        ));

        let list = r#"{"type":"request","id":"control-1","method":"block_creator.list"}"#;
        let Incoming::Request(r) = serde_json::from_str(list).unwrap() else {
            panic!("not a request");
        };
        assert_eq!(
            (r.id.as_str(), r.method.as_str()),
            ("control-1", "block_creator.list")
        );
        assert!(r.payload.is_null());

        let later = r#"{"type":"something_new","x":1}"#;
        assert!(matches!(
            serde_json::from_str(later).unwrap(),
            Incoming::Other
        ));
    }

    #[test]
    fn writes_what_the_server_accepted() {
        assert_eq!(
            value(&Outgoing::response("control-2".into(), Ok(json!({"n": 1})))),
            json!({"type":"response","id":"control-2","payload":{"n":1}})
        );
        assert_eq!(
            value(&Outgoing::response(
                "control-3".into(),
                Err(Error::not_found("no block"))
            )),
            json!({"type":"response","id":"control-3",
                   "error":{"code":"not_found","message":"no block","status":404}})
        );
        assert_eq!(
            value(&Outgoing::event("block:1", "changed", json!({}))),
            json!({"type":"event","payload":{"type":"block_event",
                   "payload":{"block_id":"block:1","name":"changed","payload":{}}}})
        );
        assert_eq!(value(&Outgoing::welcome())["protocol"], "rex.control.v1");
    }
}
