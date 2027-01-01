#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use buffa::Enumeration as _;
use trogon_sealing::{
    AadLayout, DataKey, DataKeyRef, EventType, Generation, NatsMessageId, OpenError, Opener, SealedEnvelope,
    SealingContext, StoredSubject, StreamName,
};
use trogonai_key_custody_proto::key_custody::v1alpha1::KeyRef;
use trogonai_key_custody_proto::sealing::v1::{
    AadDescriptor, AadLayout as WireAadLayout, DataKeyRef as WireDataKeyRef, DataKeySeriesId, DekWrap, SealedContent,
    SealingAlgorithm as WireSealingAlgorithm, WrappingAlgorithm as WireWrappingAlgorithm,
};

const TENANT: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567ABCDEFGHIJKLMNOPQRSTUVWX";

fn token_set_wire_layout() -> WireAadLayout {
    WireAadLayout::from_i32(5).expect("ADR 0095 requires AAD_LAYOUT_TOKEN_SET = 5")
}

fn token_set_content() -> SealedContent {
    SealedContent {
        algorithm: WireSealingAlgorithm::Aes256GcmHkdfSha256.into(),
        key_ref: WireDataKeyRef {
            series_id: DataKeySeriesId {
                value: format!("{TENANT}.token-sets"),
            }
            .into(),
            generation: 1,
        }
        .into(),
        nonce: vec![0; 12],
        ciphertext: vec![0; 16],
        wrapped_deks: vec![DekWrap {
            kek_ref: KeyRef {
                value: "platform-key".to_owned(),
            }
            .into(),
            wrapping_algorithm: WireWrappingAlgorithm::EnvelopeWrappingV1.into(),
            wrapped_dek: vec![1],
        }],
        aad_descriptor: AadDescriptor {
            layout: token_set_wire_layout().into(),
        }
        .into(),
    }
}

#[test]
fn token_set_layout_is_declared_and_round_trips_through_the_canonical_envelope() {
    let wire_layout = token_set_wire_layout();
    assert_eq!(wire_layout.proto_name(), "AAD_LAYOUT_TOKEN_SET");

    let envelope = SealedEnvelope::try_from(&token_set_content()).expect("token-set envelope");
    assert_eq!(envelope.layout().label(), "trogon/sealing/token-set/v1");
    let wire_layout: buffa::EnumValue<WireAadLayout> = wire_layout.into();
    assert_eq!(envelope.layout().to_wire(), wire_layout);
}

#[test]
fn token_set_layout_has_no_seal_or_open_context() {
    let content = token_set_content();
    let context = SealingContext::stream_event(
        TENANT.parse().expect("tenant"),
        StreamName::new("token-sets").expect("stream"),
        StoredSubject::new(format!("{TENANT}.token-sets")).expect("subject"),
        NatsMessageId::new("msg-1").expect("message id"),
        EventType::new("trogonai.secrets.TokenSet").expect("event type"),
    );

    let key_ref = DataKeyRef::new(context.series_id(), Generation::new(1).expect("generation"));
    let error = Opener::new(DataKey::new(key_ref, [7; 32]))
        .open(&content, &context)
        .expect_err("token set must not use a stream-event opener");
    match error {
        OpenError::LayoutMismatch { expected, found } => {
            assert_eq!(expected, AadLayout::StreamEvent);
            assert_eq!(found.label(), "trogon/sealing/token-set/v1");
        }
        other => panic!("expected layout mismatch, got {other:?}"),
    }
}
