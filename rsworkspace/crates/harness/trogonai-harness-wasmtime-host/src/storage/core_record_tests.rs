//! Unit tests.

use super::core_record;

#[test]
fn the_core_record_serializes_to_the_bytes_the_json_macro_produced() {
    assert_eq!(
        String::from_utf8(core_record("rust/test1")).expect("utf8"),
        r#"{"defaultModel":"rust/test1"}"#
    );
}
