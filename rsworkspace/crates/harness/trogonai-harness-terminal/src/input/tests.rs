use super::*;

#[test]
fn a_control_character_is_written_as_the_key_it_is_named_by() {
    let input = ControlInput::new(b'c').expect("a key control is held with");
    let written = serde_json::to_string(&input).expect("a control writes down");
    assert_eq!(written, r#"{"character":99}"#);
    assert_eq!(
        serde_json::from_str::<ControlInput>(&written).expect("and reads back"),
        input
    );
    assert!(serde_json::from_str::<ControlInput>(r#"{"character":32}"#).is_err());
}

#[test]
fn a_write_is_written_beside_the_name_of_what_it_carries() {
    let payload = WritePayload::text("hi").expect("something to send");
    let written = serde_json::to_string(&payload).expect("a write writes down");
    assert_eq!(written, r#"{"text":"hi"}"#);
    assert_eq!(
        serde_json::from_str::<WritePayload>(&written).expect("and reads back"),
        payload
    );
    assert!(serde_json::from_str::<WritePayload>(r#"{"text":""}"#).is_err());
}

#[test]
fn control_takes_a_letter_a_symbol_in_range_or_a_question_mark() {
    for character in *b"@A_az?" {
        assert!(ControlInput::new(character).is_ok(), "{character}");
    }
    for character in [b'0', b' ', b'{', 0] {
        assert_eq!(ControlInput::new(character), Err(InvalidControlInputError));
    }
}

#[test]
fn a_write_carries_something_and_not_too_much() {
    assert_eq!(WritePayload::text(""), Err(InvalidWritePayloadError));
    assert_eq!(
        WritePayload::paste("p".repeat(MAX_WRITE_BYTES + 1)),
        Err(InvalidWritePayloadError)
    );
    assert_eq!(WritePayload::keys(vec![]), Err(InvalidWritePayloadError));
    assert_eq!(WritePayload::controls(vec![]), Err(InvalidWritePayloadError));
    assert_eq!(
        WritePayload::keys(vec![NamedKey::Enter; MAX_WRITE_ITEMS + 1]),
        Err(InvalidWritePayloadError)
    );
}

#[test]
fn a_write_at_its_bound_is_still_a_write() {
    assert!(WritePayload::text("t".repeat(MAX_WRITE_BYTES)).is_ok());
    assert!(WritePayload::keys(vec![NamedKey::Tab; MAX_WRITE_ITEMS]).is_ok());
}
