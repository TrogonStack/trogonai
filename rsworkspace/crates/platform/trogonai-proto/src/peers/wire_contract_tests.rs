use std::fmt::Debug;

use buffa::{DecodeError, DecodeOptions, Message};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

mod boundaries_tests;
mod builders_tests;
mod events_tests;
mod fixtures;
mod messages_tests;
mod public_apis_tests;
mod reference_fields_tests;
mod rpc_tests;
mod writer_failures;

fn assert_wire_codec<M>(wire: &[u8], expected: &M)
where
    M: Message + Debug + PartialEq,
{
    assert_eq!(&M::decode_from_slice(wire).expect("owned wire decode"), expected);
    let limit = DecodeOptions::new().with_max_message_size(wire.len());
    assert_eq!(
        &limit.decode_from_slice::<M>(wire).expect("bounded owned decode"),
        expected
    );
    let mut extended = wire.to_vec();
    extended.extend_from_slice(&[0xf8, 0x07, 0x01]);
    let unknown = M::decode_from_slice(&extended).expect("owned decode skips unknown wire fields");
    assert_eq!(&unknown, expected);
    assert_eq!(unknown.encode_to_vec(), expected.encode_to_vec());
}

fn assert_json_codec<M>(fixture: Value) -> M
where
    M: Message + Debug + PartialEq + Serialize + DeserializeOwned,
{
    let message: M = serde_json::from_value(fixture.clone()).expect("peer JSON fixture");
    assert_eq!(serde_json::to_value(&message).expect("owned JSON"), fixture);
    let wire = message.try_encode_to_vec().expect("owned binary encoding");
    assert_wire_codec(&wire, &message);

    let absent: M = serde_json::from_value(json!({})).expect("absent peer fields");
    assert_wire_codec(&[], &absent);
    let mut reused = message.clone();
    reused.clear();
    assert_eq!(reused, absent);
    assert_eq!(serde_json::to_value(&reused).expect("cleared JSON"), json!({}));
    message
}

fn assert_malformed<M: Message>(wire: &[u8], expected: DecodeError) {
    assert_eq!(M::decode_from_slice(wire).err(), Some(expected));
}
