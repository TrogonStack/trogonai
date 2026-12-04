use super::*;

struct Unserializable;

impl Serialize for Unserializable {
    fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom("refused"))
    }
}

#[test]
fn a_message_that_cannot_be_serialized_is_an_error_not_an_empty_frame() {
    let err = encode_frame(&Unserializable).err().map(|err| err.to_string());
    assert_eq!(err.as_deref(), Some("could not encode a decider frame: refused"));
}

#[test]
fn a_frame_carries_its_body_length_first() -> Result<(), FrameEncodeError> {
    let frame = encode_frame(&HelloOut { t: "hello", proto: 1 })?;
    assert_eq!(&frame[..4], &((frame.len() - 4) as u32).to_be_bytes());
    assert_eq!(&frame[4..], br#"{"t":"hello","proto":1}"#);
    Ok(())
}
