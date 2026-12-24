#![cfg(feature = "payload-protection")]

use std::collections::BTreeMap;
use std::sync::Arc;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::protection::{
    canonical_decode, canonical_encode, Field, KeyAlias, KeyEntry, OriginProtection, PayloadCodec,
    PayloadProtection, ProtectedCodec, SignalIdentity,
};
use durable_nats_sdk::schedules::{ScheduleClient, ScheduleCreateOptions};
use serde_json::{json, Value as JsonValue};

fn vectors() -> JsonValue {
    serde_json::from_str(include_str!(
        "../../../../conformance/payload_protection/vectors.json"
    ))
    .expect("vectors")
}

fn b64(value: &str) -> Vec<u8> {
    URL_SAFE_NO_PAD.decode(value).expect("base64url")
}

fn b64_text(value: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(value)
}

fn field(value: &str) -> Field {
    match value {
        "param" => Field::Param,
        "value" => Field::Value,
        "signal" => Field::Signal,
        other => panic!("unknown field {other}"),
    }
}

fn test_key_entries(current: &str) -> BTreeMap<KeyAlias, KeyEntry> {
    let vectors = vectors();
    vectors["testMaterial"]["keys"]
        .as_array()
        .expect("keys")
        .iter()
        .map(|entry| {
            let alias = entry["alias"].as_str().expect("alias");
            let key = KeyEntry::new(
                b64(entry["encryptionKey"].as_str().expect("encryption key")),
                b64(entry["fingerprintKey"].as_str().expect("fingerprint key")),
                alias != current,
            )
            .expect("key entry");
            (KeyAlias::parse(alias).expect("key alias"), key)
        })
        .collect()
}

fn protection(origin: &str, current: &str) -> PayloadProtection {
    let origin_protection = OriginProtection::new(
        KeyAlias::parse(current).expect("current"),
        test_key_entries(current),
    )
    .expect("origin protection");
    PayloadProtection::single(origin, origin_protection)
}

fn codec(origin: &str, current: &str) -> ProtectedCodec {
    ProtectedCodec::new(origin, &protection(origin, current)).expect("codec")
}

fn signal_identity(vector: &JsonValue) -> SignalIdentity {
    let signal = &vector["signal"];
    SignalIdentity::new(
        signal["inbox"].as_str().expect("inbox"),
        signal["signal"].as_str().expect("signal"),
        signal["messageId"].as_str().expect("messageId"),
    )
}

fn wire_nonce(value: &durable_nats_sdk::wire::Value) -> String {
    let raw = b64(value.data.as_deref().expect("data"));
    let envelope: JsonValue = serde_json::from_slice(&raw).expect("envelope");
    envelope["nonce"].as_str().expect("nonce").to_owned()
}

fn assert_error(error: &ClientError, expected: &str, reason: &str) {
    match expected {
        "KeyNotFound" => assert!(
            matches!(error, ClientError::KeyNotFound { reason: actual, .. } if actual == reason),
            "{error:?}"
        ),
        "AuthenticationFailed" => assert!(
            matches!(error, ClientError::AuthenticationFailed { reason: actual, .. } if actual == reason),
            "{error:?}"
        ),
        "UnsupportedEnvelope" => assert!(
            matches!(error, ClientError::UnsupportedEnvelope { reason: actual, .. } if actual == reason),
            "{error:?}"
        ),
        other => panic!("unexpected expected error {other}"),
    }
}

#[test]
fn positive_promise_vectors_open_seal_and_decode() {
    let vectors = vectors();
    for vector in vectors["positive"]
        .as_array()
        .expect("positive")
        .iter()
        .filter(|vector| vector["field"] != "signal")
    {
        let alias_text = vector["alias"].as_str().expect("alias");
        let codec = codec("protected-conformance", alias_text);
        let promise_id = vector["promiseId"].as_str().expect("promise id");
        let field = field(vector["field"].as_str().expect("field"));
        let wire: durable_nats_sdk::wire::Value =
            serde_json::from_value(vector["wireValue"].clone()).expect("wire");

        let opened = codec
            .open_wire(&wire, promise_id, field, None, None)
            .unwrap_or_else(|error| panic!("{}: {error:?}", vector["id"]));
        assert_eq!(b64_text(&opened.plaintext), vector["plaintextBase64"]);
        assert_eq!(b64_text(&opened.aad), vector["aad"]);
        assert_eq!(
            canonical_decode(&opened.plaintext).expect("canonical"),
            vector["value"]
        );

        let alias = KeyAlias::parse(vector["alias"].as_str().expect("alias")).expect("alias");
        let sealed = codec
            .seal_bytes(
                &opened.plaintext,
                promise_id,
                field,
                &b64(vector["nonce"].as_str().expect("nonce")),
                &alias,
                wire.headers.as_ref(),
                None,
            )
            .expect("seal");
        assert_eq!(sealed.aad, opened.aad);
        assert_eq!(
            serde_json::to_value(&sealed.value).expect("sealed json"),
            vector["wireValue"]
        );
        assert_eq!(
            codec
                .decode(&vector["wireValue"], promise_id, field, None, None)
                .expect("decode"),
            vector["value"]
        );
    }
}

#[test]
fn positive_signal_vectors_seal_through_the_normal_path() {
    let vectors = vectors();
    for vector in vectors["positive"]
        .as_array()
        .expect("positive")
        .iter()
        .filter(|vector| vector["field"] == "signal")
    {
        let codec = codec("protected-conformance", "pp-test-a");
        let identity = signal_identity(vector);
        let wire: durable_nats_sdk::wire::Value =
            serde_json::from_value(vector["wireValue"].clone()).expect("wire");
        let opened = codec
            .open_wire(
                &wire,
                &identity.error_id(),
                Field::Signal,
                None,
                Some(&identity),
            )
            .expect("open");
        assert_eq!(b64_text(&opened.plaintext), vector["plaintextBase64"]);
        assert_eq!(b64_text(&opened.aad), vector["aad"]);

        assert_eq!(vector["nonceDerivation"], "synthetic-v1");
        let sealed = codec
            .seal_logical(
                &vector["value"],
                &identity.error_id(),
                Field::Signal,
                None,
                Some(&identity),
                None,
            )
            .expect("seal");
        assert_eq!(
            wire_nonce(&sealed),
            vector["nonce"].as_str().expect("nonce")
        );
        assert_eq!(
            serde_json::to_value(&sealed).expect("sealed json"),
            vector["wireValue"]
        );
        assert_eq!(
            codec
                .decode(
                    &vector["wireValue"],
                    &identity.error_id(),
                    Field::Signal,
                    None,
                    Some(&identity)
                )
                .expect("decode"),
            vector["value"]
        );
    }
}

#[test]
fn negative_vectors_are_typed() {
    let vectors = vectors();
    for vector in vectors["negative"].as_array().expect("negative") {
        let origin = vector["origin"].as_str().expect("origin");
        if vector["operation"] == "schedule.create" {
            let protected = protection(origin, "pp-test-a");
            let codec = PayloadCodec::for_origin(origin, Some(&protected)).expect("codec");
            let transport = Arc::new(Transport::with_codec(
                Arc::new(LocalNetwork::new()),
                origin,
                codec,
            ));
            let error = futures::executor::block_on(ScheduleClient::new(transport).create(
                ScheduleCreateOptions::new(
                    "schedule",
                    "* * * * *",
                    "promise-{{.timestamp}}",
                    i64::MAX,
                ),
            ))
            .expect_err("schedule refusal");
            assert_error(
                &error,
                vector["expectedError"].as_str().expect("expected"),
                vector["expectedReason"].as_str().expect("reason"),
            );
            continue;
        }

        let current = "pp-test-a";
        let mut keys = test_key_entries(current);
        if let Some(replacements) = vector["useKeyFromAlias"].as_object() {
            for (alias, source) in replacements {
                let target = KeyAlias::parse(alias).expect("target alias");
                let source = KeyAlias::parse(source.as_str().expect("source")).expect("source");
                let source_entry = keys.get(&source).expect("source key").clone();
                let read_only = keys.get(&target).expect("target key").read_only();
                keys.insert(
                    target,
                    KeyEntry::new(
                        source_entry.encryption_key().as_bytes(),
                        source_entry.fingerprint_key().as_bytes(),
                        read_only,
                    )
                    .expect("replacement key"),
                );
            }
        }
        let origin_protection =
            OriginProtection::new(KeyAlias::parse(current).expect("current"), keys)
                .expect("origin protection");
        let codec = ProtectedCodec::new(
            origin,
            &PayloadProtection::single(origin, origin_protection),
        )
        .expect("codec");

        let field = field(vector["field"].as_str().expect("field"));
        let error = if field == Field::Signal {
            let identity = signal_identity(vector);
            codec
                .decode(
                    &vector["value"],
                    &identity.error_id(),
                    field,
                    None,
                    Some(&identity),
                )
                .expect_err("negative signal")
        } else {
            codec
                .decode(
                    &vector["value"],
                    vector["promiseId"].as_str().expect("promise id"),
                    field,
                    None,
                    None,
                )
                .expect_err("negative value")
        };
        assert_error(
            &error,
            vector["expectedError"].as_str().expect("expected"),
            vector["expectedReason"].as_str().expect("reason"),
        );
    }
}

#[test]
fn fingerprint_vectors_match() {
    let vectors = vectors();
    let codec = codec("protected-conformance", "pp-test-a");
    for vector in vectors["fingerprints"].as_array().expect("fingerprints") {
        let alias = KeyAlias::parse(vector["alias"].as_str().expect("alias")).expect("alias");
        let arguments = &vector["arguments"];
        assert_eq!(
            b64_text(&canonical_encode(arguments).expect("canonical")),
            vector["canonicalArgumentEncoding"]
        );
        let fingerprint = codec
            .fingerprint(arguments, Some(&alias))
            .expect("fingerprint");
        assert_eq!(fingerprint, vector["expectedFingerprint"]);
        assert!(codec
            .verify_fingerprint(&fingerprint, arguments)
            .expect("verify"));
        if let Some(other) = vector["sameFingerprintAs"].as_str() {
            assert_eq!(
                fingerprint,
                vectors["fingerprints"]
                    .as_array()
                    .expect("fingerprints")
                    .iter()
                    .find(|entry| entry["id"] == other)
                    .expect("same fingerprint")["expectedFingerprint"]
            );
        }
    }
}

#[test]
fn invalid_fingerprint_vectors_are_typed() {
    let vectors = vectors();
    let codec = codec("protected-conformance", "pp-test-a");
    for vector in vectors["invalidFingerprints"]
        .as_array()
        .expect("invalid fingerprints")
    {
        let error = codec
            .verify_fingerprint(vector["value"].as_str().expect("value"), &json!({}))
            .expect_err("invalid fingerprint");
        assert_error(
            &error,
            vector["expectedError"].as_str().expect("expected"),
            vector["expectedReason"].as_str().expect("reason"),
        );
    }
}

#[test]
fn signal_nonce_is_stable_and_promise_nonces_are_random() {
    let codec = codec("protected-conformance", "pp-test-a");
    let payload = json!({"token": "secret"});
    let first_identity = SignalIdentity::new("inbox", "approval", "m-1");
    let first = codec
        .seal_logical(
            &payload,
            "signal-context",
            Field::Signal,
            None,
            Some(&first_identity),
            None,
        )
        .expect("first");
    let retry = codec
        .seal_logical(
            &payload,
            "signal-context",
            Field::Signal,
            None,
            Some(&first_identity),
            None,
        )
        .expect("retry");
    assert_eq!(
        serde_json::to_value(&first).expect("first json"),
        serde_json::to_value(&retry).expect("retry json")
    );

    let other_identity = SignalIdentity::new("inbox", "approval", "m-2");
    let other = codec
        .seal_logical(
            &payload,
            "signal-context",
            Field::Signal,
            None,
            Some(&other_identity),
            None,
        )
        .expect("other");
    assert_ne!(wire_nonce(&first), wire_nonce(&other));

    let promise_first = codec
        .seal_logical(
            &json!({"same": "value"}),
            "run",
            Field::Value,
            None,
            None,
            None,
        )
        .expect("promise first");
    let promise_second = codec
        .seal_logical(
            &json!({"same": "value"}),
            "run",
            Field::Value,
            None,
            None,
            None,
        )
        .expect("promise second");
    assert_ne!(wire_nonce(&promise_first), wire_nonce(&promise_second));
}

#[test]
fn keyring_debug_output_redacts_key_bytes() {
    let key = KeyEntry::new([7_u8; 32], [9_u8; 32], false).expect("key");
    let rendered = format!("{key:?}");
    assert!(!rendered.contains("070707"));
    assert!(!rendered.contains("090909"));
    assert!(KeyEntry::new([1_u8; 32], [1_u8; 32], false).is_err());
    assert!(KeyEntry::new([1_u8; 31], [2_u8; 32], false).is_err());
}

#[test]
fn clear_codec_refuses_a_protected_value() {
    let codec = codec("protected-conformance", "pp-test-a");
    let protected = codec
        .seal_logical(
            &json!({"secret": "value"}),
            "run",
            Field::Value,
            None,
            None,
            None,
        )
        .expect("seal");
    let error = durable_nats_sdk::codec::decode::<JsonValue>(&protected).expect_err("refused");
    assert!(matches!(
        error,
        ClientError::UnsupportedEnvelope { reason, .. } if reason == "protection_not_configured"
    ));
}
