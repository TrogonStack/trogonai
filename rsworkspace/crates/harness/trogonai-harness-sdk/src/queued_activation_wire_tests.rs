use super::text_input_wire;

#[test]
fn the_text_input_wire_form_is_byte_exact() {
    assert_eq!(
        text_input_wire("a \"quoted\" \u{e9} line\n").expect("encoded"),
        r#"[{"type":"text","text":"a \"quoted\" é line\n"}]"#
    );
}
