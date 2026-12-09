use super::*;

#[test]
fn token_set_layout_is_distinct_from_the_adr_0083_layouts() {
    assert_eq!(AadLayout::TokenSet as i32, 5);
    assert_ne!(AadLayout::TokenSet as i32, AadLayout::KvRecord as i32);
}

#[test]
fn envelope_round_trips_the_versioned_wire_form() {
    let envelope = TokenSetEnvelope {
        series_id: "tenant.token-sets".to_owned(),
        generation: 1,
        wraps: vec![TokenSetWrap {
            kek_ref: "key-1".to_owned(),
            wrapped_dek: vec![1, 2, 3],
        }],
        nonce: [7; 12],
        ciphertext: vec![9; 32],
    };
    let decoded = TokenSetEnvelope::decode(&envelope.encode()).expect("decode");
    assert_eq!(decoded, envelope);
}

#[test]
fn envelope_refuses_an_unknown_version() {
    let envelope = TokenSetEnvelope {
        series_id: "tenant.token-sets".to_owned(),
        generation: 1,
        wraps: vec![TokenSetWrap {
            kek_ref: "key-1".to_owned(),
            wrapped_dek: vec![1],
        }],
        nonce: [0; 12],
        ciphertext: vec![0; 16],
    };
    let mut encoded = envelope.encode();
    encoded[0] = 99;
    assert_eq!(TokenSetEnvelope::decode(&encoded), Err(EnvelopeError::Version));
}

#[test]
fn customer_managed_wire_preserves_both_ordered_wraps() {
    let wire = SealedContent {
        algorithm: SealingAlgorithm::Aes256GcmHkdfSha256 as i32,
        key_ref: Some(DataKeyRef {
            series_id: Some(DataKeySeriesId {
                value: "tenant.token-sets".to_owned(),
            }),
            generation: 1,
        }),
        nonce: vec![0; 12],
        ciphertext: vec![0; 16],
        wrapped_deks: ["platform-key", "customer-key"]
            .into_iter()
            .map(|key| DekWrap {
                kek_ref: Some(KeyRef { value: key.to_owned() }),
                wrapping_algorithm: WrappingAlgorithm::EnvelopeWrappingV1 as i32,
                wrapped_dek: vec![1],
            })
            .collect(),
        aad_descriptor: Some(AadDescriptor {
            layout: AadLayout::TokenSet as i32,
        }),
    };
    let mut encoded = vec![TOKEN_SET_ENVELOPE_VERSION];
    encoded.extend_from_slice(&wire.encode_to_vec());
    let decoded = TokenSetEnvelope::decode(&encoded).expect("decode both wraps");
    assert_eq!(decoded.encode(), encoded);
}
