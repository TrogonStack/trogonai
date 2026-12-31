//! Assertions every generated protobuf crate runs against its own messages.

use std::fmt::Debug;
use std::io::{self, Write};

use buffa::json_helpers::ProtoElemJson;
use buffa::type_registry::TypeRegistry;
use buffa::{DecodeError, DecodeOptions, Message, MessageName};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub fn assert_wire_codec<M>(wire: &[u8], expected: &M)
where
    M: Message + Debug + PartialEq,
{
    assert_eq!(&M::decode_from_slice(wire).expect("owned decode"), expected);

    let options = DecodeOptions::new().with_max_message_size(wire.len());
    assert_eq!(
        &options.decode_from_slice::<M>(wire).expect("bounded owned decode"),
        expected
    );

    let mut extended = wire.to_vec();
    extended.extend_from_slice(&[0xf8, 0x07, 0x01]);
    assert_eq!(
        &M::decode_from_slice(&extended).expect("unknown field owned decode"),
        expected
    );
}

pub fn assert_json_codec<M>(json: Value) -> M
where
    M: Message + Debug + PartialEq + Serialize + DeserializeOwned + ProtoElemJson,
{
    let message: M = serde_json::from_value(json.clone()).expect("JSON fixture decode");
    assert_eq!(serde_json::to_value(&message).expect("owned JSON"), json);
    assert_proto_sequence(vec![message.clone()], json!([json.clone()]));
    let wire = message.try_encode_to_vec().expect("owned encode");
    assert_wire_codec(&wire, &message);

    let empty: M = serde_json::from_value(json!({})).expect("absent JSON fields");
    assert_wire_codec(&[], &empty);
    let mut reused = message.clone();
    reused.clear();
    assert_eq!(reused, empty);
    assert_wire_codec(&reused.try_encode_to_vec().expect("cleared wire"), &empty);
    assert_eq!(
        serde_json::to_value(&reused).expect("cleared JSON"),
        serde_json::to_value(&empty).expect("default JSON")
    );
    message
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "M: ProtoElemJson")]
struct ProtoBatch<M> {
    #[serde(with = "buffa::json_helpers::proto_seq")]
    messages: Vec<M>,
}

pub fn assert_proto_sequence<T: ProtoElemJson + Debug + PartialEq>(values: Vec<T>, expected: Value) {
    let batch = ProtoBatch { messages: values };
    let batch_json = json!({"messages": expected});
    assert_eq!(serde_json::to_value(&batch).expect("repeated field JSON"), batch_json);
    let decoded: ProtoBatch<T> = serde_json::from_value(batch_json).expect("repeated field decode");
    assert_eq!(decoded.messages, batch.messages);
    assert!(serde_json::from_value::<ProtoBatch<T>>(json!({"messages": [null]})).is_err());
    let empty: ProtoBatch<T> = serde_json::from_value(json!({"messages": null})).expect("null collection");
    assert!(empty.messages.is_empty());
}

pub fn assert_malformed<M: Message>(wire: &[u8], expected: DecodeError) {
    assert_eq!(M::decode_from_slice(wire).err(), Some(expected));
}

pub fn assert_collection_limit<M: Message + Debug + PartialEq>(wire: &[u8]) {
    let bounded = DecodeOptions::new().with_element_memory_limit(0);
    assert_eq!(
        bounded.decode_from_slice::<M>(wire).err(),
        Some(DecodeError::ElementMemoryLimitExceeded)
    );
    let expected = M::decode_from_slice(wire).expect("valid collection wire");
    let allowed = DecodeOptions::new().with_element_memory_limit(4096);
    assert_eq!(
        allowed.decode_from_slice::<M>(wire).expect("bounded collection"),
        expected
    );
}

pub fn assert_diagnostic<M: DeserializeOwned + Debug>(input: Value, fields: &[&str]) {
    let message: M = serde_json::from_value(input).expect("diagnostic fixture");
    let diagnostic = format!("{message:?}");
    for field in fields {
        assert!(diagnostic.contains(field), "missing {field:?} in {diagnostic}");
    }
}

struct InterruptedWriter {
    bytes: Vec<u8>,
    capacity: usize,
}

impl Write for InterruptedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let accepted = bytes.len().min(self.capacity - self.bytes.len());
        if accepted == 0 && !bytes.is_empty() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.bytes.extend_from_slice(&bytes[..accepted]);
        Ok(accepted)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn assert_write_errors(value: &impl Serialize, expected: &Value) {
    let complete = serde_json::to_vec(value).expect("complete JSON serialization");
    assert_eq!(
        serde_json::from_slice::<Value>(&complete).expect("complete JSON value"),
        *expected
    );
    for capacity in 0..complete.len() {
        let mut writer = InterruptedWriter {
            bytes: Vec::new(),
            capacity,
        };
        let error = serde_json::to_writer(&mut writer, value).expect_err("interrupted JSON write");
        assert_eq!(error.io_error_kind(), Some(io::ErrorKind::BrokenPipe));
        assert_eq!(writer.bytes, complete[..capacity]);
    }
    let mut writer = InterruptedWriter {
        bytes: Vec::new(),
        capacity: complete.len(),
    };
    serde_json::to_writer(&mut writer, value).expect("exact-capacity JSON write");
    assert_eq!(writer.bytes, complete);
}

pub fn assert_message_write_errors<M>(expected: Value)
where
    M: Message + Serialize + DeserializeOwned,
{
    let message: M = serde_json::from_value(expected.clone()).expect("JSON fixture");
    assert_write_errors(&message, &expected);
}

pub fn assert_registered<M: Message + MessageName + DeserializeOwned + Serialize>(
    registry: &TypeRegistry,
    input: Value,
) {
    let expected: M = serde_json::from_value(input.clone()).expect("typed registry fixture");
    let entry = registry.json_any_by_url(M::TYPE_URL).expect("registered message URL");
    let wire = (entry.from_json)(input).expect("registered JSON codec");
    assert_eq!(wire, expected.encode_to_vec());
    assert_eq!(
        (entry.to_json)(&wire).expect("registered wire codec"),
        serde_json::to_value(&expected).expect("typed JSON")
    );
    assert!((entry.to_json)(b"\x00").is_err());
    assert!((entry.from_json)(json!(false)).is_err());
}

pub fn assert_field_wire_types<M: Message>(length_delimited: &[u8], varints: &[u8]) {
    for (expected, fields) in [(2_u8, length_delimited), (0, varints)] {
        let actual = if expected == 2 { 0 } else { 2 };
        for &field in fields {
            assert_malformed::<M>(
                &[field << 3 | actual, 0],
                DecodeError::WireTypeMismatch {
                    field_number: u32::from(field),
                    expected,
                    actual,
                },
            );
            let incomplete = [field << 3 | expected, if expected == 2 { 1 } else { 0x80 }];
            assert_malformed::<M>(&incomplete, DecodeError::UnexpectedEof);
        }
    }
}

pub fn assert_embedded_validation<M: Message>(fields: &[u8]) {
    for &field in fields {
        assert_malformed::<M>(&[field << 3 | 2, 1, 0], DecodeError::InvalidFieldNumber);
        assert_malformed::<M>(
            &[field << 3 | 2, 0, field << 3 | 2, 1, 0],
            DecodeError::InvalidFieldNumber,
        );
    }
}
