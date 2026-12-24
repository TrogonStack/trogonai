//! Unit tests.

use serde_json::Value;

use super::object;

#[test]
fn an_object_keeps_the_order_of_its_entries() {
    let value = object([
        ("zebra", Value::from(1)),
        ("alpha", Value::Null),
        ("middle", Value::from("text")),
    ]);
    assert_eq!(
        serde_json::to_string(&value).expect("an object serializes"),
        r#"{"zebra":1,"alpha":null,"middle":"text"}"#
    );
}

#[test]
fn a_repeated_key_keeps_the_last_value() {
    let value = object([("key", Value::from(1)), ("key", Value::from(2))]);
    assert_eq!(
        serde_json::to_string(&value).expect("an object serializes"),
        r#"{"key":2}"#
    );
}
