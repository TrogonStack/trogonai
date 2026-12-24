use std::fmt::Debug;

use buffa::json_helpers::ProtoElemJson;
use buffa::{DecodeError, DecodeOptions, Message};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(feature = "schedules")]
mod datetime_tests;
mod diagnostic_tests;
mod error_options_tests;
#[cfg(any(feature = "decider", feature = "grpc-nats-micro", feature = "schedules"))]
mod json_write_tests;
#[cfg(any(feature = "decider", feature = "grpc-nats-micro", feature = "schedules"))]
mod registry_codec_tests;
mod wire_boundary_tests;

#[cfg(feature = "audit")]
mod audit_tests;
#[cfg(all(feature = "decider", feature = "schedules"))]
mod decider_tests;
#[cfg(feature = "decider")]
mod fault_codec_tests;
#[cfg(feature = "gateway")]
mod gateway_surface_tests;
#[cfg(feature = "gateway")]
mod gateway_tests;
#[cfg(feature = "gateway")]
mod gateway_wire_tests;
#[cfg(any(feature = "decider", feature = "grpc-nats-micro"))]
mod google_rpc_tests;
#[cfg(any(feature = "decider", feature = "grpc-nats-micro"))]
mod map_boundary_tests;
#[cfg(feature = "model-access")]
mod model_access_tests;
#[cfg(feature = "policy")]
mod policy_tests;
#[cfg(feature = "grpc-nats-micro")]
mod protocol_tests;
#[cfg(feature = "schedules")]
mod scheduler_constructor_tests;
#[cfg(feature = "schedules")]
mod scheduler_enum_tests;
#[cfg(feature = "schedules")]
mod scheduler_json_tests;
#[cfg(feature = "schedules")]
mod scheduler_merge_tests;
#[cfg(feature = "schedules")]
mod scheduler_tests;
#[cfg(feature = "secrets-exchange")]
mod secrets_exchange_tests;

fn assert_wire_codec<M>(wire: &[u8], expected: &M)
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

fn assert_json_codec<M>(json: Value) -> M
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

fn assert_proto_sequence<T: ProtoElemJson + Debug + PartialEq>(values: Vec<T>, expected: Value) {
    let batch = ProtoBatch { messages: values };
    let batch_json = json!({"messages": expected});
    assert_eq!(serde_json::to_value(&batch).expect("repeated field JSON"), batch_json);
    let decoded: ProtoBatch<T> = serde_json::from_value(batch_json).expect("repeated field decode");
    assert_eq!(decoded.messages, batch.messages);
    assert!(serde_json::from_value::<ProtoBatch<T>>(json!({"messages": [null]})).is_err());
    let empty: ProtoBatch<T> = serde_json::from_value(json!({"messages": null})).expect("null collection");
    assert!(empty.messages.is_empty());
}

fn assert_malformed<M: Message>(wire: &[u8], expected: DecodeError) {
    assert_eq!(M::decode_from_slice(wire).err(), Some(expected));
}

fn assert_collection_limit<M: Message + Debug + PartialEq>(wire: &[u8]) {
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
