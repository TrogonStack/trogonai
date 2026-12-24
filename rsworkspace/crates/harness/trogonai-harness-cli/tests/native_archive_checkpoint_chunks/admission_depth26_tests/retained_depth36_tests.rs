//! Retained checkpoint depth journeys for native checkpoint publication.
#![allow(clippy::panic, clippy::unwrap_used)]
use super::*;
use trogonai_harness_session::conversation_event::{
    ConversationAssistant, ConversationCheckpoint, ConversationEnvelope, ConversationEvent, ConversationInterruption,
    ConversationUser, encode_conversation_frame,
};
use trogonai_harness_session::conversation_transition::{ConversationStateView, validate_conversation_transition_line};

fn encoded(seq: u64, event: ConversationEvent) -> String {
    let line = encode_conversation_frame(&ConversationEnvelope {
        compatibility_usage_totals: None,
        schema_version: trogonai_harness_session::conversation_frame::CONVERSATION_SCHEMA_VERSION,
        seq,
        timestamp_ms: 10,
        event,
    })
    .unwrap();
    assert!(
        validate_conversation_transition_line(
            &ConversationStateView {
                last_seq: seq - 1,
                ..Default::default()
            },
            &line,
        )
        .is_ok(),
        "C33A_ENCODED_TRANSITION_SETUP"
    );
    line
}

fn user() -> ConversationEvent {
    ConversationEvent::User(ConversationUser {
        text: "unfinished repair boundary".to_owned(),
        images: Vec::new(),
        work_id: None,
        message_id: None,
        operations: Vec::new(),
    })
}

fn assistant() -> ConversationEvent {
    ConversationEvent::Assistant(ConversationAssistant {
        text: "discarded response suffix".to_owned(),
        provider_replay: None,
        standalone_response: false,
    })
}

fn interruption() -> ConversationEvent {
    ConversationEvent::Interrupted(ConversationInterruption {
        definition: None,
        reason: trogonai_harness_types::history::InterruptedTerminalReason::Failed,
        partial_text: None,
        command_replay_ref: None,
        command_replay_bytes: None,
        command_artifact_ref: None,
        files: Vec::new(),
        turn_summary: None,
        cancellation_origin: trogonai_harness_types::CancellationOrigin::Turn,
    })
}

fn null_recovery_at(fixture: &Fixture, bound: u64) {
    let mut value: serde_json::Value = serde_json::from_slice(&read(fixture, "recovery.json")).unwrap();
    let instance: u64 = serde_json::from_slice(&read(fixture, COUNTER)).unwrap();
    assert_eq!(value["component_generation"], format!("instance-{instance}"));
    value["checkpoint"] = serde_json::Value::Null;
    value["conversation_seq"] = bound.into();
    put(fixture, "recovery.json", &serde_json::to_vec(&value).unwrap());
}

fn unfinished(canonical: bool, context: bool, torn: bool, policy: &str, ahead: bool) {
    let fixture = if canonical {
        canonical_seed()
    } else {
        legacy_seed(Some(3)).0
    };
    let base_seq = seq(&fixture);
    let prefix = archive_bytes(&fixture);
    null_recovery_at(&fixture, base_seq);
    let mut retained = prefix.clone();
    let mut observed = prefix;
    observed.extend_from_slice(encoded(base_seq + 1, user()).as_bytes());
    observed.extend_from_slice(encoded(base_seq + 2, assistant()).as_bytes());
    let retained_seq = if context {
        observed.extend_from_slice(
            encoded(
                base_seq + 3,
                ConversationEvent::ContextCheckpoint(ConversationCheckpoint {
                    covers_through_seq: base_seq,
                    summary: "retained context boundary".to_owned(),
                }),
            )
            .as_bytes(),
        );
        retained = observed.clone();
        observed.extend_from_slice(encoded(base_seq + 4, assistant()).as_bytes());
        base_seq + 3
    } else {
        base_seq
    };
    let observed_seq = if context { base_seq + 4 } else { base_seq + 2 };
    null_recovery_at(&fixture, retained_seq);
    let mut expected_bytes = retained.clone();
    if context {
        expected_bytes.extend_from_slice(encoded(retained_seq + 1, interruption()).as_bytes());
    }
    put(&fixture, "events.jsonl", &expected_bytes);
    let expected = fixture.load();
    assert!(expected.recovery_checkpoint.is_none(), "C33A_NULL_CONTROL_ORACLE_SETUP");
    assert_eq!(seq(&fixture), retained_seq + u64::from(context));
    if context {
        assert!(
            expected
                .history
                .turns()
                .iter()
                .any(|turn| matches!(turn, HistoryTurn::CompactedSummary(_))),
            "C33A_CONTEXT_ORACLE_SETUP"
        );
    }
    null_recovery_at(&fixture, if ahead { observed_seq } else { retained_seq });
    if torn {
        observed.extend_from_slice(b"{\"schema_version\":1,\"seq\":");
    }
    put(&fixture, "events.jsonl", &observed);
    let instance: u64 = serde_json::from_slice(&read(&fixture, COUNTER)).unwrap();
    assert!(instance > 1, "C33A_NONZERO_COUNTER_SETUP");
    let counter = match policy {
        "missing" => None,
        "stale" => Some((instance - 1).to_string().into_bytes()),
        "valid" => Some(instance.to_string().into_bytes()),
        "gap" => Some((instance + 7).to_string().into_bytes()),
        _ => panic!("unknown counter policy"),
    };
    match &counter {
        Some(bytes) => put(&fixture, COUNTER, bytes),
        None => remove(&fixture, COUNTER),
    }
    if ahead || matches!(policy, "missing" | "stale") {
        refuse_loaded(
            &fixture,
            ConversationStorageError::InvalidMetadata,
            "C33A_RETAINED_ADMISSION_REFUSES_BEFORE_EITHER_REPAIR",
        );
    } else {
        let (result, truncates, syncs) = observed_writable(&fixture);
        assert!(
            result.is_ok(),
            "C33A_RETAINED_CONTROL_VALID: {:?}",
            result.as_ref().err()
        );
        let session = result.unwrap();
        assert!(session.state() == &expected, "C33A_FULL_STATE_AFTER_REPAIR");
        assert_eq!(session.position().through_seq.get(), retained_seq + u64::from(context));
        drop(session);
        let repairs = 1 + u64::from(torn);
        assert_eq!(
            (truncates, syncs),
            (repairs, repairs + u64::from(context)),
            "C33A_EXACT_REPAIR_COUNTS_PLUS_CONTEXT_INTERRUPTION_SYNC"
        );
        assert_eq!(
            archive_bytes(&fixture),
            expected_bytes,
            "C33A_EXACT_RETAINED_BYTES_AND_OPTIONAL_INTERRUPTION"
        );
        assert_state(&fixture, &expected, "C33A_FULL_REOPEN_STATE");
    }
    match counter {
        Some(bytes) => assert_eq!(read(&fixture, COUNTER), bytes),
        None => assert!(
            block_on(fixture.store.handle().stat_child(&LeafName::new(COUNTER).unwrap()))
                .unwrap()
                .is_none()
        ),
    }
}

macro_rules! unfinished_case {
    ($name:ident, $canonical:expr, $context:expr, $torn:expr, $policy:expr, $ahead:expr) => {
        #[test]
        fn $name() {
            unfinished($canonical, $context, $torn, $policy, $ahead);
        }
    };
}
unfinished_case!(
    legacy_discarded_numeric_null_bound_refuses,
    false,
    false,
    false,
    "valid",
    true
);
unfinished_case!(
    canonical_discarded_numeric_null_bound_refuses,
    true,
    false,
    false,
    "valid",
    true
);
unfinished_case!(
    legacy_retained_numeric_null_bound_repairs,
    false,
    false,
    false,
    "valid",
    false
);
unfinished_case!(
    canonical_retained_numeric_null_bound_repairs,
    true,
    false,
    false,
    "valid",
    false
);
unfinished_case!(
    legacy_missing_counter_unfinished_refuses,
    false,
    false,
    false,
    "missing",
    false
);
unfinished_case!(
    canonical_missing_counter_unfinished_refuses,
    true,
    false,
    false,
    "missing",
    false
);
unfinished_case!(
    legacy_stale_counter_unfinished_refuses,
    false,
    false,
    false,
    "stale",
    false
);
unfinished_case!(
    canonical_stale_counter_unfinished_refuses,
    true,
    false,
    false,
    "stale",
    false
);
unfinished_case!(legacy_gap_counter_unfinished_repairs, false, false, false, "gap", false);
unfinished_case!(
    canonical_gap_counter_unfinished_repairs,
    true,
    false,
    false,
    "gap",
    false
);
unfinished_case!(
    legacy_context_discarded_bound_refuses,
    false,
    true,
    false,
    "valid",
    true
);
unfinished_case!(
    canonical_context_discarded_bound_refuses,
    true,
    true,
    false,
    "valid",
    true
);
unfinished_case!(
    legacy_context_retained_bound_repairs,
    false,
    true,
    false,
    "valid",
    false
);
unfinished_case!(
    canonical_context_retained_bound_repairs,
    true,
    true,
    false,
    "valid",
    false
);
unfinished_case!(
    legacy_unfinished_and_torn_discarded_bound_refuses,
    false,
    false,
    true,
    "valid",
    true
);
unfinished_case!(
    canonical_unfinished_and_torn_discarded_bound_refuses,
    true,
    false,
    true,
    "valid",
    true
);
unfinished_case!(
    legacy_unfinished_and_torn_retained_bound_repairs_twice,
    false,
    false,
    true,
    "valid",
    false
);
unfinished_case!(
    canonical_unfinished_and_torn_retained_bound_repairs_twice,
    true,
    false,
    true,
    "valid",
    false
);
unfinished_case!(
    canonical_context_and_torn_discarded_bound_refuses,
    true,
    true,
    true,
    "valid",
    true
);
unfinished_case!(
    canonical_context_and_torn_retained_bound_repairs_twice,
    true,
    true,
    true,
    "valid",
    false
);

#[test]
fn invalid_complete_suffix_is_validated_before_retention() {
    for canonical in [false, true] {
        let fixture = if canonical {
            canonical_seed()
        } else {
            legacy_seed(Some(3)).0
        };
        let n = seq(&fixture);
        null_recovery_at(&fixture, n);
        let mut bytes = archive_bytes(&fixture);
        bytes.extend_from_slice(encoded(n + 1, user()).as_bytes());
        bytes.extend_from_slice(encoded(n + 2, user()).as_bytes());
        put(&fixture, "events.jsonl", &bytes);
        refuse_loaded(
            &fixture,
            ConversationStorageError::Writer(ConversationWriterError::InvalidConversationFrame),
            "C33A_INVALID_DISCARDED_EVIDENCE_NOT_HIDDEN",
        );
    }
}

fn nested_scalar(depth: usize, object: bool, scalar: &str) -> String {
    let (open, close) = if object { ("{\"x\":", "}") } else { ("[", "]") };
    format!("{}{scalar}{}", open.repeat(depth), close.repeat(depth))
}

fn boundary_routes(line: &str, accepted: bool) {
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(line).is_ok(),
        accepted,
        "C33B_WORKSPACE_DEFAULT_SERDE_SETUP"
    );
    assert_eq!(
        trogonai_harness_session::conversation_event::decode_conversation_envelope(line).is_ok(),
        accepted,
        "C33B_REAL_WIRE_DEPTH_RAW_PARITY"
    );
    assert_eq!(
        trogonai_harness_session::conversation_frame::decode_conversation_frame(line).is_ok(),
        accepted,
        "C33B_REAL_WIRE_DEPTH_LIGHTWEIGHT_PARITY"
    );
    assert_eq!(
        validate_conversation_transition_line(
            &ConversationStateView {
                last_seq: 6,
                ..Default::default()
            },
            line
        )
        .is_ok(),
        accepted,
        "C33B_REAL_WIRE_DEPTH_TRANSITION_PARITY"
    );
}

fn ordinary_tail_route(tail: &str, accepted: bool, direct: bool) {
    let (fixture, expected, _) = legacy_seed(None);
    let n = seq(&fixture);
    let prefix = append_tail(&fixture, tail);
    if direct {
        let before = large_visible(fixture.store.handle().as_ref(), &[]);
        let root = block_on(fixture.store.handle().stat()).unwrap();
        let (result, truncates, syncs) = observe_writer(&fixture);
        if accepted {
            assert!(
                result.is_ok(),
                "C33B_SCALAR_TAIL_DIRECT_REPAIRS: {:?}",
                result.as_ref().err()
            );
            let writer = result.unwrap();
            assert_eq!(writer.last_seq(), n);
            assert_eq!(writer.committed_bytes(), prefix.len() as u64);
            drop(writer);
            assert_eq!((truncates, syncs), (1, 1));
            assert_eq!(archive_bytes(&fixture), prefix);
            assert_state(&fixture, &expected, "C33B_DIRECT_FULL_REOPEN_STATE");
        } else {
            assert!(
                matches!(result, Err(ConversationWriterError::InvalidConversationFrame)),
                "C33B_WIRE_DEPTH_DIRECT_REFUSAL"
            );
            assert_eq!((truncates, syncs), (0, 0));
            assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
            assert_eq!(block_on(fixture.store.handle().stat()).unwrap(), root);
        }
    } else if accepted {
        repair_loaded(&fixture, prefix, expected, "C33B_SCALAR_TAIL_LOADED_REPAIRS");
    } else {
        refuse_loaded(
            &fixture,
            ConversationStorageError::Writer(ConversationWriterError::InvalidConversationFrame),
            "C33B_WIRE_DEPTH_LOADED_REFUSAL",
        );
    }
}

fn ordinary_tail_routes(tail: &str, accepted: bool) {
    ordinary_tail_route(tail, accepted, true);
    ordinary_tail_route(tail, accepted, false);
}

fn scalar_boundary(object: bool, scalar: &str, route: u8) {
    // A scalar serde_json cannot represent (1e400 without its arbitrary_precision
    // feature) is refused on the wire at any depth, so the depth boundary only
    // applies to scalars the workspace's serde_json setup can parse.
    let representable = serde_json::from_str::<serde_json::Value>(scalar).is_ok();
    for (nested, accepted) in [(126, true), (127, false)] {
        let value = nested_scalar(nested, object, scalar);
        if route == 0 {
            boundary_routes(&ordinary_with_unknown(&value, true), accepted && representable);
        } else {
            ordinary_tail_route(&ordinary_with_unknown(&value, false), accepted, route == 1);
        }
    }
}
macro_rules! scalar_case {
    ($complete:ident, $direct:ident, $loaded:ident, $object:expr, $scalar:expr) => {
        #[test]
        fn $complete() {
            scalar_boundary($object, $scalar, 0);
        }
        #[test]
        fn $direct() {
            scalar_boundary($object, $scalar, 1);
        }
        #[test]
        fn $loaded() {
            scalar_boundary($object, $scalar, 2);
        }
    };
}
scalar_case!(
    array_zero_wire_boundary,
    array_zero_direct_tail_boundary,
    array_zero_loaded_tail_boundary,
    false,
    "0"
);
scalar_case!(
    array_negative_wire_boundary,
    array_negative_direct_tail_boundary,
    array_negative_loaded_tail_boundary,
    false,
    "-1"
);
scalar_case!(
    array_decimal_wire_boundary,
    array_decimal_direct_tail_boundary,
    array_decimal_loaded_tail_boundary,
    false,
    "1.0"
);
scalar_case!(
    array_large_exponent_wire_boundary,
    array_large_exponent_direct_tail_boundary,
    array_large_exponent_loaded_tail_boundary,
    false,
    "1e400"
);
scalar_case!(
    array_large_integer_wire_boundary,
    array_large_integer_direct_tail_boundary,
    array_large_integer_loaded_tail_boundary,
    false,
    "18446744073709551616"
);
scalar_case!(
    object_zero_wire_boundary,
    object_zero_direct_tail_boundary,
    object_zero_loaded_tail_boundary,
    true,
    "0"
);
scalar_case!(
    object_negative_wire_boundary,
    object_negative_direct_tail_boundary,
    object_negative_loaded_tail_boundary,
    true,
    "-1"
);
scalar_case!(
    object_decimal_wire_boundary,
    object_decimal_direct_tail_boundary,
    object_decimal_loaded_tail_boundary,
    true,
    "1.0"
);
scalar_case!(
    object_large_exponent_wire_boundary,
    object_large_exponent_direct_tail_boundary,
    object_large_exponent_loaded_tail_boundary,
    true,
    "1e400"
);
scalar_case!(
    object_large_integer_wire_boundary,
    object_large_integer_direct_tail_boundary,
    object_large_integer_loaded_tail_boundary,
    true,
    "18446744073709551616"
);

#[test]
fn actual_reserved_number_key_wire_object_consumes_container() {
    for object in [false, true] {
        for (depth, accepted) in [(125, true), (126, false)] {
            let value = nested_scalar(depth, object, "{\"$serde_json::private::Number\":\"0\"}");
            boundary_routes(&ordinary_with_unknown(&value, true), accepted);
            ordinary_tail_routes(&ordinary_with_unknown(&value, false), accepted);
        }
    }
}

#[test]
fn delimiters_quotes_backslashes_and_utf8_in_strings_do_not_consume_depth() {
    for text in ["[{]}\\\"[", "\\\\\"{}[]", "雪[\\\"{]", "\\\\\\\"[{}]"] {
        let scalar = serde_json::to_string(text).unwrap();
        for object in [false, true] {
            let value = nested_scalar(126, object, &scalar);
            boundary_routes(&ordinary_with_unknown(&value, true), true);
            ordinary_tail_routes(&ordinary_with_unknown(&value, false), true);
        }
    }
}

#[test]
fn already_seen_escaped_canonical_and_schema4_evidence_survives_eof() {
    for tail in [
        "{\"canonical_check\\u0070oint\":",
        "{\"schema_vers\\u0069on\":4,\"unknown\":{\"x\":",
        r#"{"schema_version":4,"unknown":["\\\""#,
    ] {
        ordinary_tail_routes(tail, false);
    }
}

fn policy_routes(line: &str, accepted: bool, valid_seq: u64) {
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(line).unwrap()["seq"].as_u64(),
        Some(valid_seq),
        "C33_POLICY_SEQUENCE_SETUP_INDEPENDENT_OF_CORRUPTED_FIELD"
    );
    raw_predecessor(line, accepted);
    assert_eq!(
        validate_conversation_transition_line(
            &ConversationStateView {
                last_seq: valid_seq - 1,
                ..Default::default()
            },
            line
        )
        .is_ok(),
        accepted,
        "C33_PREDECESSOR_POLICY_TRANSITION_WITH_INDEPENDENT_SEQUENCE"
    );
}

#[test]
fn complete_predecessor_wire_policy_table_reaches_transition_validation() {
    let base = descriptor_with_predecessor(None);
    let valid_seq = serde_json::from_str::<serde_json::Value>(&base).unwrap()["seq"]
        .as_u64()
        .unwrap();
    policy_routes(&base, true, valid_seq);
    policy_routes(
        &descriptor_with_predecessor(Some(serde_json::Value::Null)),
        true,
        valid_seq,
    );
    policy_routes(&descriptor_with_predecessor(Some(valid_predecessor())), true, valid_seq);
    for field in ["manifest", "permission", "recovery"] {
        let mut value = valid_predecessor();
        value["recovery"] = serde_json::json!(vec![2u8; 32]);
        if field == "recovery" {
            value["manifest"] = serde_json::json!(vec![1u8; 32]);
        }
        value.as_object_mut().unwrap().remove(field);
        policy_routes(&descriptor_with_predecessor(Some(value)), true, valid_seq);
    }
    let mut all_missing = valid_predecessor();
    for field in ["manifest", "permission", "recovery"] {
        all_missing.as_object_mut().unwrap().remove(field);
    }
    policy_routes(&descriptor_with_predecessor(Some(all_missing)), false, valid_seq);
    let mut all_null = valid_predecessor();
    all_null["manifest"] = serde_json::Value::Null;
    policy_routes(&descriptor_with_predecessor(Some(all_null)), false, valid_seq);
    for bad in [
        serde_json::json!([0]),
        serde_json::json!(vec![0; 33]),
        serde_json::json!(vec![256; 32]),
        serde_json::json!("hash"),
        serde_json::Value::Null,
    ] {
        let mut value = valid_predecessor();
        value["generation"] = bad;
        policy_routes(&descriptor_with_predecessor(Some(value)), false, valid_seq);
    }
    for field in ["manifest", "permission", "recovery"] {
        let mut value = valid_predecessor();
        value[field] = serde_json::json!([1]);
        policy_routes(&descriptor_with_predecessor(Some(value)), false, valid_seq);
    }
    let mut unknown = valid_predecessor();
    unknown["unknown"] = 1.into();
    policy_routes(&descriptor_with_predecessor(Some(unknown)), false, valid_seq);
    for bad in [
        serde_json::json!(false),
        serde_json::json!([]),
        serde_json::json!("predecessor"),
    ] {
        policy_routes(&descriptor_with_predecessor(Some(bad)), false, valid_seq);
    }
    let valid = descriptor_with_predecessor(Some(valid_predecessor()));
    let duplicate = valid.replacen("\"predecessor\":{", "\"predecessor\":{\"manifest\":null,", 1);
    assert_ne!(duplicate, valid);
    policy_routes(&duplicate, false, valid_seq);
}

fn descriptor_case(field: &str, bad: serde_json::Value) {
    let valid = descriptor_with_predecessor(None);
    let mut value: serde_json::Value = serde_json::from_str(&valid).unwrap();
    let valid_seq = value["seq"].as_u64().unwrap();
    policy_routes(&valid, true, valid_seq);
    value["canonical_checkpoint"][field] = bad;
    policy_routes(&format!("{value}\n"), false, valid_seq);
}
#[test]
fn descriptor_first_sequence_zero_isolated() {
    descriptor_case("first_seq", 0.into());
}
#[test]
fn descriptor_instance_zero_isolated() {
    descriptor_case("instance", 0.into());
}
#[test]
fn descriptor_chunk_count_isolated() {
    let valid = descriptor_with_predecessor(None);
    let value: serde_json::Value = serde_json::from_str(&valid).unwrap();
    descriptor_case(
        "chunks",
        (value["canonical_checkpoint"]["chunks"].as_u64().unwrap() + 1).into(),
    );
}
#[test]
fn descriptor_presence_with_positive_bytes_isolated() {
    descriptor_case("presence", "absent".into());
}
#[test]
fn descriptor_total_cap_isolated_from_chunk_count_and_presence() {
    let valid = descriptor_with_predecessor(None);
    let mut value: serde_json::Value = serde_json::from_str(&valid).unwrap();
    let valid_seq = value["seq"].as_u64().unwrap();
    policy_routes(&valid, true, valid_seq);
    let maximum = 64_u64 * 1024 * 1024;
    value["canonical_checkpoint"]["total_bytes"] = maximum.into();
    value["canonical_checkpoint"]["chunks"] = maximum.div_ceil(1024 * 1024).into();
    value["canonical_checkpoint"]["presence"] = "present".into();
    policy_routes(&format!("{value}\n"), true, valid_seq);
    let total = maximum + 1;
    value["canonical_checkpoint"]["total_bytes"] = total.into();
    value["canonical_checkpoint"]["chunks"] = total.div_ceil(1024 * 1024).into();
    value["canonical_checkpoint"]["presence"] = "present".into();
    policy_routes(&format!("{value}\n"), false, valid_seq);
}
#[test]
fn descriptor_absent_checksum_isolated_from_presence_and_chunk_count() {
    let valid = descriptor_with_predecessor(None);
    let mut value: serde_json::Value = serde_json::from_str(&valid).unwrap();
    let valid_seq = value["seq"].as_u64().unwrap();
    value["canonical_checkpoint"]["total_bytes"] = 0.into();
    value["canonical_checkpoint"]["chunks"] = 0.into();
    value["canonical_checkpoint"]["presence"] = "absent".into();
    value["canonical_checkpoint"]["checksum"] = serde_json::to_value(ContentHash::of(&[])).unwrap();
    policy_routes(&format!("{value}\n"), true, valid_seq);
    value["canonical_checkpoint"]["checksum"] = serde_json::json!(vec![0u8; 32]);
    policy_routes(&format!("{value}\n"), false, valid_seq);
}

#[test]
fn shallow_physical_cap_refuses_through_direct_and_loaded_routes() {
    let tail = format!("{{\"unknown\":\"{}", "a".repeat(8 * 1024 * 1024));
    assert!(tail.len() > 8 * 1024 * 1024);
    ordinary_tail_routes(&tail, false);
}
#[test]
fn descriptor_zero_bytes_present_isolated() {
    let valid = descriptor_with_predecessor(None);
    let mut value: serde_json::Value = serde_json::from_str(&valid).unwrap();
    let valid_seq = value["seq"].as_u64().unwrap();
    value["canonical_checkpoint"]["total_bytes"] = 0.into();
    value["canonical_checkpoint"]["chunks"] = 0.into();
    value["canonical_checkpoint"]["presence"] = "absent".into();
    value["canonical_checkpoint"]["checksum"] = serde_json::to_value(ContentHash::of(&[])).unwrap();
    policy_routes(&format!("{value}\n"), true, valid_seq);
    value["canonical_checkpoint"]["presence"] = "present".into();
    policy_routes(&format!("{value}\n"), false, valid_seq);
}
#[test]
fn descriptor_checksum_fixed_hash_shape_isolated() {
    descriptor_case("checksum", serde_json::json!([0]));
}
