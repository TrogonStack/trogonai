//! MCP wire properties: a line is classified as the message that was written,
//! whatever order its fields come in, and compacting a frame keeps its meaning
//! while putting it on one line.

use arbitrary::Arbitrary;
use serde_json::Value;
use trogonai_harness_mcp::compact_json::compact;
use trogonai_harness_mcp::stdio::{Inbound, ResponseId, classify_inbound};

const KEYS: &[&str] = &[
    "\"jsonrpc\"",
    "\"id\"",
    "\"method\"",
    "\"params\"",
    "\"result\"",
    "\"error\"",
    "\"resultType\"",
    "\"code\"",
    "\"message\"",
    "\"data\"",
    "\"\\u006dethod\"",
    "\"x\"",
];

const VALUES: &[&str] = &[
    "\"2.0\"",
    "\"1.0\"",
    "1",
    "0",
    "-1",
    "9007199254740991",
    "18446744073709551616",
    "\"42\"",
    "\"042\"",
    "null",
    "true",
    "1.5",
    "1e3",
    "\"tools/list\"",
    "\"a\\\\b\"",
    "\"\\u00e9\\ud83d\\ude00\"",
    "\"\\ud800\"",
    "\"\"",
    "{}",
    "[]",
    "[1,\"a\",{}]",
    "\"input_required\"",
    "-32601",
];

const SPACES: &[&str] = &["", " ", "\t", "\n", "\r\n"];
const RESULTS: &[&str] = &[
    "{}",
    "{\"tools\":[]}",
    "{\"resultType\":\"input_required\",\"x\":1}",
    "{ \"a\" : [1, {\"b\":null}] }",
];
const METHODS: &[&str] = &["ping", "notifications/tools/list_changed", "elicitation/create"];

#[derive(Debug, Clone, Copy, Arbitrary)]
pub enum Kind {
    Result,
    Failure,
    Notification,
    Request,
}

#[derive(Debug, Clone, Arbitrary)]
pub struct WellFormed {
    kind: Kind,
    text_id: bool,
    id: u32,
    code: i32,
    method: u8,
    result: u8,
    with_params: bool,
    with_unknown_key: bool,
    escaped_unknown_key: bool,
    order: Vec<u8>,
    spaces: Vec<u8>,
}

#[derive(Debug, Clone, Arbitrary)]
pub enum Edit {
    Byte(u8),
    Piece(u8),
}

#[derive(Debug, Clone, Arbitrary)]
pub struct Damaged {
    members: Vec<(u8, u8, u8)>,
    nested: Vec<(u8, u8)>,
    edits: Vec<(u16, Edit)>,
}

#[derive(Debug, Clone, Arbitrary)]
pub enum Input {
    WellFormed(WellFormed),
    Damaged(Damaged),
}

fn pick<'a>(table: &'a [&'a str], index: u8) -> &'a str {
    table[usize::from(index) % table.len()]
}

/// A line is compacted onto one line and means what it meant, and a line that
/// is a message is classified without disagreeing with its own fields.
pub fn compacting_keeps_the_frame_and_classification_matches_its_fields(line: &str) {
    let compacted = compact(line);
    assert!(!compacted.contains(['\n', '\r']));
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return;
    };
    assert_eq!(
        serde_json::from_str::<Value>(&compacted).expect("compacted JSON still parses"),
        value
    );
    let Ok(inbound) = classify_inbound(&value) else {
        return;
    };
    let object = value.as_object().expect("a classified frame is an object");
    match inbound {
        Inbound::Request { id, method } => {
            assert_eq!(object.get("id"), Some(id));
            assert_eq!(object.get("method").and_then(Value::as_str), Some(method));
        }
        Inbound::Notification(method) => {
            assert_eq!(object.get("method").and_then(Value::as_str), Some(method));
            assert!(!object.contains_key("id"));
        }
        Inbound::Cancelled(_) | Inbound::Progress(_) => {
            assert!(object.contains_key("method") && !object.contains_key("id"));
        }
        Inbound::Response(ResponseId::Integer(number)) => {
            assert_eq!(object.get("id").and_then(Value::as_u64), Some(number));
            assert!(!object.contains_key("method"));
        }
        Inbound::Response(ResponseId::Text(text)) => {
            assert_eq!(object.get("id").and_then(Value::as_str), Some(text));
            assert!(!object.contains_key("method"));
        }
    }
}

#[derive(Debug, PartialEq)]
enum Expected {
    ResponseInteger(u64),
    ResponseText(String),
    Notification(&'static str),
    Request { id: Value, method: &'static str },
}

fn well_formed_line(input: &WellFormed) -> (String, Expected) {
    let id = if input.text_id {
        format!("\"{}\"", input.id)
    } else {
        input.id.to_string()
    };
    let method = pick(METHODS, input.method);
    let result = pick(RESULTS, input.result);
    let mut fields: Vec<(&str, String)> = vec![("\"jsonrpc\"", "\"2.0\"".to_owned())];
    match input.kind {
        Kind::Result => {
            fields.push(("\"id\"", id.clone()));
            fields.push(("\"result\"", result.to_owned()));
        }
        Kind::Failure => {
            fields.push(("\"id\"", id.clone()));
            fields.push((
                "\"error\"",
                format!("{{\"code\":{},\"message\":\"no\\nway\"}}", input.code),
            ));
        }
        Kind::Notification | Kind::Request => {
            if matches!(input.kind, Kind::Request) {
                fields.push(("\"id\"", id.clone()));
            }
            fields.push(("\"method\"", format!("\"{method}\"")));
            if input.with_params {
                fields.push(("\"params\"", result.to_owned()));
            }
        }
    }
    if input.with_unknown_key {
        let key = if input.escaped_unknown_key {
            "\"\\u0078\""
        } else {
            "\"x\""
        };
        fields.push((key, "[1,{\"y\":null}]".to_owned()));
    }
    for index in (1..fields.len()).rev() {
        let other = usize::from(input.order.get(index).copied().unwrap_or(0)) % (index + 1);
        fields.swap(index, other);
    }
    let mut spaces = input.spaces.iter().cycle();
    let mut space = || spaces.next().map_or("", |index| pick(SPACES, *index));
    let mut line = String::from("{");
    for (position, (key, value)) in fields.iter().enumerate() {
        if position > 0 {
            line.push(',');
        }
        line.push_str(&format!("{}{key}{}:{}{value}{}", space(), space(), space(), space()));
    }
    line.push('}');
    let expected = match input.kind {
        Kind::Result | Kind::Failure if input.text_id => Expected::ResponseText(input.id.to_string()),
        Kind::Result | Kind::Failure => Expected::ResponseInteger(u64::from(input.id)),
        Kind::Notification => Expected::Notification(method_static(method)),
        Kind::Request => Expected::Request {
            id: serde_json::from_str(&id).expect("an id"),
            method: method_static(method),
        },
    };
    (line, expected)
}

fn method_static(method: &str) -> &'static str {
    METHODS
        .iter()
        .copied()
        .find(|known| *known == method)
        .expect("a known method")
}

/// A message built to be accepted comes back as exactly the message written.
pub fn well_formed_frame_is_classified_as_written(input: &WellFormed) {
    let (line, expected) = well_formed_line(input);
    let value: Value = serde_json::from_str(&line).expect("generated well formed JSON");
    let inbound = classify_inbound(&value).expect("a well formed frame");
    let matches = match (&inbound, &expected) {
        (
            Inbound::Request { id, method },
            Expected::Request {
                id: want_id,
                method: want,
            },
        ) => *id == want_id && method == want,
        (Inbound::Notification(method), Expected::Notification(want)) => method == want,
        (Inbound::Response(ResponseId::Integer(id)), Expected::ResponseInteger(want)) => id == want,
        (Inbound::Response(ResponseId::Text(id)), Expected::ResponseText(want)) => id == want,
        _ => false,
    };
    assert!(matches, "{line}: {inbound:?} against {expected:?}");
    compacting_keeps_the_frame_and_classification_matches_its_fields(&line);
}

fn damaged_line(input: &Damaged) -> String {
    let mut line = String::from("{");
    for (index, (key, value, space)) in input.members.iter().take(7).enumerate() {
        if index > 0 {
            line.push(',');
        }
        line.push_str(pick(SPACES, *space));
        line.push_str(pick(KEYS, *key));
        line.push(':');
        match input.nested.get(index) {
            Some((inner_key, inner_value)) if inner_key % 4 == 0 => {
                line.push_str(&format!(
                    "{{{}:{}}}",
                    pick(KEYS, *inner_key),
                    pick(VALUES, *inner_value)
                ));
            }
            _ => line.push_str(pick(VALUES, *value)),
        }
    }
    line.push('}');
    let mut bytes = line.into_bytes();
    for (at, edit) in input.edits.iter().take(2) {
        let at = usize::from(*at) % (bytes.len() + 1);
        match edit {
            Edit::Byte(byte) => bytes.insert(at, *byte),
            Edit::Piece(index) => {
                let tail = bytes.split_off(at);
                bytes.extend_from_slice(pick(VALUES, *index).as_bytes());
                bytes.extend(tail);
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

pub fn check(input: &Input) {
    match input {
        Input::WellFormed(input) => well_formed_frame_is_classified_as_written(input),
        Input::Damaged(input) => {
            compacting_keeps_the_frame_and_classification_matches_its_fields(&damaged_line(input));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pretty_printed_and_raw_newline_frames_compact_to_one_line() {
        for line in [
            "{\n  \"jsonrpc\": \"2.0\",\n  \"id\": 1,\n  \"result\": {}\n}",
            "{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"params\":{\"a\":\"x\ny\"}}",
            "{\"method\":\"notifications/progress\",\"params\":{}}",
            "{\"id\":18446744073709551616,\"result\":{}}",
        ] {
            compacting_keeps_the_frame_and_classification_matches_its_fields(line);
        }
    }

    #[test]
    fn seeds_pass_every_property() {
        crate::seeds::replay("mcp_wire", check);
    }
}
