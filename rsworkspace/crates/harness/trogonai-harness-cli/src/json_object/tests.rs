//! Behaviour tests for the ordered JSON builders.

use super::{object, to_json};
use serde_json::Value;

#[test]
fn object_keeps_insertion_order_and_last_duplicate_wins_in_first_position() {
    let built = object([("b", Value::from(1)), ("a", Value::from(2)), ("b", Value::from(3))]);
    assert_eq!(serde_json::to_string(&built).unwrap(), r#"{"b":3,"a":2}"#);
}

#[test]
fn to_json_serializes_options_and_strings_like_the_macro() {
    assert_eq!(serde_json::to_string(&to_json(&Some("x"))).unwrap(), r#""x""#);
    assert_eq!(serde_json::to_string(&to_json(&Option::<u8>::None)).unwrap(), "null");
}
