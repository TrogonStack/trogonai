use super::*;

#[test]
fn serialized_json_equality_preserves_typed_values_and_object_order_independence() {
    let cases = [
        ("{}", " { } ", true),
        ("{\"a\":1,\"b\":[true,null]}", "{\"b\":[true,null],\"a\":1}", true),
        ("{\"a\":\"A\"}", "{\"a\":\"\\u0041\"}", true),
        ("[1,2]", "[2,1]", false),
        ("{\"a\":1}", "{\"b\":1}", false),
        ("1", "1.0", false),
        ("null", "false", false),
        ("{]", "{}", false),
        ("{]", "{]", true),
    ];
    for (left, right, equal) in cases {
        assert_eq!(serialized_equal(left, right), equal, "left={left:?} right={right:?}");
    }
}

#[test]
fn serialized_json_equality_traverses_nested_values() {
    let depth = 64;
    let left = format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
    let right = format!("{}1{}", "[ ".repeat(depth), " ]".repeat(depth));
    assert!(serialized_equal(&left, &right));
}
