use super::*;

#[test]
fn a_false_boolean_a_zero_and_an_empty_string_are_still_written() {
    assert_eq!(any_value(&Value::Bool(false)).finish(), [0x10, 0x00]);
    assert_eq!(any_value(&Value::Int(0)).finish(), [0x18, 0x00]);
    assert_eq!(any_value(&Value::Str(String::new())).finish(), [0x0a, 0x00]);
    assert_eq!(any_value(&Value::Bool(true)).finish(), [0x10, 0x01]);
}
