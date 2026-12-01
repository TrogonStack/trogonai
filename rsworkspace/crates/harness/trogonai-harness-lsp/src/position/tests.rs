use super::*;

fn wire(line: u32, character: u32) -> WirePosition {
    WirePosition { line, character }
}

#[test]
fn utf16_positions_land_on_the_right_character() {
    // "é" is one UTF-16 unit, "𝄞" is two; the error is on `x`.
    let text = "fn a() {}\nlet é𝄞 = x;\n";
    let position = to_position(text, wire(1, 10), PositionEncoding::Utf16);
    assert_eq!(position, Position { line: 2, column: 10 });
    assert_eq!(line_at(text, 1).unwrap(), "let é𝄞 = x;");
    assert_eq!(
        line_at(text, 1).unwrap().chars().nth(9),
        Some('x'),
        "column 10 is the tenth character"
    );
}

#[test]
fn the_same_character_has_a_different_offset_in_each_encoding() {
    let line = "let é𝄞 = x;";
    assert_eq!(to_wire_character(line, 10, PositionEncoding::Utf16), 10);
    assert_eq!(to_wire_character(line, 10, PositionEncoding::Utf8), 13);
    assert_eq!(to_wire_character(line, 10, PositionEncoding::Utf32), 9);
    for encoding in [PositionEncoding::Utf16, PositionEncoding::Utf8, PositionEncoding::Utf32] {
        let offset = to_wire_character(line, 10, encoding);
        assert_eq!(to_position(line, wire(0, offset), encoding).column, 10, "{encoding:?}");
    }
}

#[test]
fn an_offset_past_the_line_or_a_line_past_the_text_is_still_placed() {
    assert_eq!(
        to_position("ab\r\ncd", wire(0, 99), PositionEncoding::Utf16),
        Position { line: 1, column: 3 }
    );
    assert_eq!(
        to_position("ab", wire(7, 3), PositionEncoding::Utf16),
        Position { line: 8, column: 1 }
    );
}

#[test]
fn an_unknown_encoding_name_means_the_protocol_default() {
    assert_eq!(PositionEncoding::from_name(Some("utf-8")), PositionEncoding::Utf8);
    assert_eq!(PositionEncoding::from_name(Some("ebcdic")), PositionEncoding::Utf16);
    assert_eq!(PositionEncoding::from_name(None), PositionEncoding::Utf16);
}
