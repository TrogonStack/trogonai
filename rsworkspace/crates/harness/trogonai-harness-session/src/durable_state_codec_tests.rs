use crate::session_metadata::SessionMetadataError;
use std::num::NonZeroUsize;

use trogonai_harness_types::execution::ExecutionMemory;
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::{ContentHash, UserTurn};

use super::*;

#[test]
fn every_recovery_action_label_round_trips_and_older_labels_still_load() {
    for action in [
        ModelRecoveryAction::RetryingRequest,
        ModelRecoveryAction::ContinuingResponse,
        ModelRecoveryAction::RegeneratingTool,
        ModelRecoveryAction::ContinuingAfterTool,
        ModelRecoveryAction::DeliveringResponse,
        ModelRecoveryAction::ReconcilingTool,
        ModelRecoveryAction::WaitingForConnectivity,
        ModelRecoveryAction::CheckingLiveness,
        ModelRecoveryAction::Paused,
    ] {
        assert_eq!(parse_action(action_label(action)).unwrap(), action);
    }
    assert_eq!(
        parse_action("continuing_after_tool").unwrap(),
        ModelRecoveryAction::ContinuingAfterTool
    );
    assert_eq!(parse_action("paused").unwrap(), ModelRecoveryAction::Paused);
}

fn generation(number: u64) -> NonZeroU64 {
    NonZeroU64::new(number).expect("a generation")
}

fn turn(text: &str) -> HistoryTurn {
    HistoryTurn::from(AssistantHistoryTurn::new(UserTurn::new(text), "answered"))
}

fn rule(canonical: impl Into<Vec<u8>>) -> SessionRule {
    SessionRule::new(
        RuleId::new(generation(1)),
        RuleKey::new(RuleKind::Command, RuleIdentity::new(canonical).expect("an identity")),
        DisplayIdentity::new("git status").expect("an identity"),
        ConfirmedDecision::Allow,
        generation(2),
    )
}

fn permissions() -> SessionPermissions {
    SessionPermissions::from_rules(generation(3), vec![rule("git status")])
        .expect("rules one session could have issued")
}

fn checkpoint() -> RecoveryCheckpoint {
    RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: generation(4),
        user: UserTurn::new("keep going"),
        assistant_source: DurableBytes::new("as far as it got"),
        execution: ExecutionMemory::default(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::ContinuingResponse,
        tool_state: RecoveryToolState::Uncertain,
        authority: TurnAuthority::new(
            ProviderId::Gateway,
            ModelId::new("anthropic/claude-sonnet-4").expect("a model name"),
        ),
        requested_fast_mode: true,
        fast_mode: false,
        attempts: ProviderAttempts::restored(NonZeroUsize::new(3).expect("three"), 1, true)
            .expect("a budget that adds up"),
    }
}

fn state() -> DurableSessionState {
    let mut state = DurableSessionState::new(
        SessionId::new("01HZ").expect("a session name"),
        WorkspaceRoot::new("/projects/trogonai").expect("an absolute root"),
        UnixMillis::new(1_700_000_000_000),
        DurableSessionPreferences::new(ModelId::new("anthropic/claude-opus-4").expect("a model name")),
    );
    state.history = DurableHistory::new(vec![turn("first"), turn("second")]);
    state.total_input_tokens = 120;
    state.total_output_tokens = 45;
    state.permission_state = permissions();
    state.last_subagent_work_id = Some(WorkId::new("job-9").expect("a work id"));
    state.recovery_checkpoint = Some(checkpoint());
    state
}

fn written(state: &DurableSessionState) -> String {
    let mut out = String::new();
    encode_state(&mut out, state).expect("a session this wrote");
    out
}

fn record(state: &DurableSessionState) -> Map<String, Value> {
    serde_json::from_str(&written(state)).expect("what was written is a json object")
}

fn decoded(record: &Map<String, Value>) -> Result<DurableSessionState, SessionFormatError> {
    decode_state(&Value::Object(record.clone()).to_string(), DecodeLimits::default())
}

fn legacy_decoded(record: &Map<String, Value>) -> Result<DurableSessionState, SessionFormatError> {
    decode_legacy_state(&Value::Object(record.clone()).to_string(), DecodeLimits::default())
}

fn old_usage_json() -> Value {
    serde_json::from_str(
            r#"{"billing":"complete","api_duration_complete":true,"wall_duration_complete":true,"code_complete":true,"next_sequence":2,"settled_through_sequence":1,
"api_duration_ms":10,"wall_duration_ms":20,"total_cost":1,"input_tokens":10,"output_tokens":3,"cache_read_tokens":2,"cache_write_tokens":0,"billable_web_search_calls":0,"lines_added":0,"lines_removed":0,
"models":[{"model":"rust/test1","first_sequence":1,"total_cost":1,"input_tokens":10,"output_tokens":3,"cache_read_tokens":2,"cache_write_tokens":0,"billable_web_search_calls":0}],"pending":[]}"#,
        )
        .expect("well-formed JSON")
}

#[test]
fn a_session_written_down_reads_back_as_the_session_it_was_written_from() {
    let state = state();
    assert_eq!(decode_state(&written(&state), DecodeLimits::default()), Ok(state));
}

#[test]
fn a_new_session_is_written_with_the_durable_v1_field_order() {
    let state = DurableSessionState::new(
        SessionId::new("01HZ").expect("a session name"),
        WorkspaceRoot::new("/projects/trogonai").expect("an absolute root"),
        UnixMillis::new(1_700_000_000_000),
        DurableSessionPreferences::new(ModelId::new("anthropic/claude-opus-4").expect("a model name")),
    );
    let json = written(&state);
    assert!(
            json.starts_with(
                r#"{"id":"01HZ","origin_workspace_root":"/projects/trogonai","workspace_root":"/projects/trogonai","created_at_ms":1700000000000,"updated_at_ms":1700000000000,"conversation_language":"und","preferences":{"model":"anthropic/claude-opus-4""#
            ),
            "durable state field order is the file format: {json}"
        );
    assert_eq!(
        decode_state(&json, DecodeLimits::default()).expect("a new session this wrote"),
        state
    );
}

#[test]
fn what_was_written_is_measured_by_the_record_alone() {
    let mut out = String::from("older bytes");
    let summary = encode_state(&mut out, &state()).expect("a session this wrote");
    let record = &out["older bytes".len()..];
    assert_eq!(summary.encoded_bytes, record.len());
    assert_eq!(summary.digest, ContentHash::of(record.as_bytes()));
}

#[test]
fn a_record_whose_fields_arrive_out_of_turn_is_not_one_this_wrote() {
    let full = record(&state());
    let mut entries: Vec<_> = full.iter().map(|(key, value)| (key.clone(), value.clone())).collect();
    entries.swap(1, 2);
    let shuffled: Map<String, Value> = entries.into_iter().collect();
    assert_eq!(decoded(&shuffled), Err(SessionFormatError::Malformed));
}

#[test]
fn a_record_carrying_a_field_this_trogonai_does_not_know_is_refused() {
    let mut full = record(&state());
    full.insert("mood".to_owned(), "cheerful".into());
    assert_eq!(decoded(&full), Err(SessionFormatError::Malformed));
}

#[test]
fn a_session_written_before_any_of_this_was_recorded_reads_back_without_it() {
    let mut full = record(&state());
    for key in [
        "context_history_start",
        "permission_state",
        "last_subagent_work_id",
        "recovery_checkpoint",
    ] {
        full.shift_remove(key);
    }
    let state = decoded(&full).expect("a session an older trogonai wrote");
    assert_eq!(state.history.context_start(), 0);
    assert_eq!(state.permission_state, SessionPermissions::new());
    assert_eq!(state.last_subagent_work_id, None);
    assert_eq!(state.recovery_checkpoint, None);
}

#[test]
fn a_field_added_after_the_ones_that_follow_it_is_not_read_as_that_field() {
    let mut full = record(&state());
    let permissions = full.shift_remove("permission_state").expect("a session with rules");
    full.insert("permission_state".to_owned(), permissions);
    assert_eq!(
        decoded(&full),
        Err(SessionFormatError::Malformed),
        "permission_state was written before the fields it now sits behind"
    );
}

fn with_old_usage(full: &Map<String, Value>, usage: &Value) -> Map<String, Value> {
    let mut old = Map::new();
    for (key, value) in full {
        old.insert(key.clone(), value.clone());
        if key == "permission_state" {
            old.insert("usage".to_owned(), usage.clone());
        }
    }
    old
}

#[test]
fn an_old_session_usage_field_is_skipped_in_its_place_and_the_rest_loads() {
    let state = state();
    let old = with_old_usage(&record(&state), &old_usage_json());
    assert_eq!(decoded(&old), Ok(state.clone()));
    assert_eq!(legacy_decoded(&old), Ok(state.clone()));
    let rewritten = written(&decoded(&old).expect("an old session"));
    assert!(!rewritten.contains("\"usage\""), "{rewritten}");
    assert_eq!(rewritten, written(&state));
}

#[test]
fn an_old_session_usage_field_that_no_longer_parses_is_still_skipped() {
    let state = state();
    let old = with_old_usage(&record(&state), &Value::from("{broken accounting"));
    assert_eq!(decoded(&old), Ok(state));
}

#[test]
fn a_usage_field_out_of_its_old_place_is_refused() {
    let mut full = record(&state());
    full.insert("usage".to_owned(), Value::Null);
    assert_eq!(decoded(&full), Err(SessionFormatError::Malformed));
    assert_eq!(legacy_decoded(&full), Err(SessionFormatError::Malformed));
}

#[test]
fn more_turns_than_a_reader_will_hold_is_refused_before_they_are_read() {
    let written = written(&state());
    assert_eq!(
        decode_state(
            &written,
            DecodeLimits {
                max_history_turns: 1,
                ..DecodeLimits::default()
            }
        ),
        Err(SessionFormatError::Malformed)
    );
    assert!(
        decode_state(
            &written,
            DecodeLimits {
                max_history_turns: 2,
                ..DecodeLimits::default()
            }
        )
        .is_ok(),
        "the ceiling is what a session may hold, not what it may not reach"
    );
}

#[test]
fn a_record_larger_than_a_reader_will_hold_is_refused_before_it_is_read() {
    let written = written(&state());
    assert_eq!(
        decode_state(
            &written,
            DecodeLimits {
                max_value_bytes: written.len() - 1,
                ..DecodeLimits::default()
            }
        ),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn a_project_that_is_not_one_fixed_place_is_refused() {
    let mut full = record(&state());
    full.insert("workspace_root".to_owned(), "projects/trogonai".into());
    assert_eq!(decoded(&full), Err(SessionFormatError::Malformed));
}

#[test]
fn a_model_name_that_could_not_be_sent_as_it_is_spelled_is_refused_on_the_way_in() {
    let mut full = record(&state());
    full["preferences"]["model"] = " anthropic/claude-opus-4".into();
    assert_eq!(decoded(&full), Err(SessionFormatError::Malformed));
}

#[test]
fn a_rule_written_at_a_generation_the_session_never_issued_is_refused() {
    let stored = permission_state_json(&permissions());
    let mut record = stored.as_object().expect("an object").clone();
    record.insert("next_generation".to_owned(), Value::from(2u64));
    assert_eq!(
        parse_permission_state(&Value::Object(record)),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn two_rules_answering_for_the_same_call_are_refused() {
    let stored = permission_state_json(&permissions());
    let mut record = stored.as_object().expect("an object").clone();
    let rules = record
        .get_mut("rules")
        .and_then(Value::as_array_mut)
        .expect("the rules");
    let mut second = rules[0].as_object().expect("a rule").clone();
    second.insert("id".to_owned(), Value::from(2u64));
    rules.push(Value::Object(second));
    assert_eq!(
        parse_permission_state(&Value::Object(record)),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn rules_written_under_a_schema_no_trogonai_wrote_are_refused() {
    let stored = permission_state_json(&permissions());
    let mut record = stored.as_object().expect("an object").clone();
    record.insert("schema_version".to_owned(), Value::from(3u64));
    assert_eq!(
        parse_permission_state(&Value::Object(record)),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn what_a_rule_answers_for_is_kept_whether_or_not_it_is_text() {
    let state = SessionPermissions::from_rules(generation(3), vec![rule(vec![0xff, 0x00])])
        .expect("rules one session could have issued");
    let stored = permission_state_json(&state);
    assert_eq!(
        stored["rules"][0]["canonical"]["encoding"], "base64",
        "a path that is not text is still a path a rule answers for"
    );
    assert_eq!(parse_permission_state(&stored), Ok(state));
}

#[test]
fn a_cut_off_turn_reads_back_as_the_turn_that_was_cut_off() {
    let checkpoint = checkpoint();
    assert_eq!(
        parse_recovery_checkpoint(&recovery_checkpoint_json(&checkpoint)),
        Ok(checkpoint)
    );
}

#[test]
fn a_cut_off_turn_that_spent_more_attempts_than_it_had_is_refused() {
    let mut stored = recovery_checkpoint_json(&checkpoint());
    stored["consumed_provider_attempts"] = Value::from(4u64);
    assert_eq!(parse_recovery_checkpoint(&stored), Err(SessionFormatError::Malformed));
}

#[test]
fn a_cut_off_turn_that_names_no_turn_is_refused() {
    let mut stored = recovery_checkpoint_json(&checkpoint());
    stored["turn_id"] = Value::from(0u64);
    assert_eq!(parse_recovery_checkpoint(&stored), Err(SessionFormatError::Malformed));
}

#[test]
fn a_cut_off_turn_written_under_another_version_is_refused() {
    let mut stored = recovery_checkpoint_json(&checkpoint());
    stored["version"] = Value::from(99u64);
    assert_eq!(parse_recovery_checkpoint(&stored), Err(SessionFormatError::Malformed));
}

#[test]
fn a_route_model_stored_as_bytes_no_name_could_hold_is_refused() {
    let json = r#"{"version":1,"turn_id":1,"user":{"text":"saved","images":[]},"assistant_source":"partial","execution":{"schema_version":3,"tool_steps":[],"files":[]},"cause":"response_interrupted","action":"continuing_response","tool_state":"none","route_model":{"encoding":"base64","data":"/wA="},"requested_fast_mode":false,"fast_mode":false,"max_provider_attempts":3,"consumed_provider_attempts":0,"outstanding_reservation":false}"#;
    let value: Value = serde_json::from_str(json).expect("json");
    assert_eq!(parse_recovery_checkpoint(&value), Err(SessionFormatError::Malformed));
}

#[test]
fn a_history_only_checkpoint_round_trips_with_an_explicit_disposition() {
    let mut checkpoint = checkpoint();
    checkpoint.disposition = RecoveryCheckpointDisposition::HistoryOnly;
    let encoded = encode_recovery_checkpoint(&checkpoint).unwrap();
    let value: Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(value["version"], 3);
    assert_eq!(value["disposition"], "history_only");
    assert_eq!(decode_recovery_checkpoint(&encoded).unwrap(), checkpoint);
    let mut downgraded = value.clone();
    downgraded["version"] = Value::from(2);
    assert!(parse_recovery_checkpoint(&downgraded).is_err());
    let mut unknown = value;
    unknown["disposition"] = Value::String("continuable".to_owned());
    assert!(parse_recovery_checkpoint(&unknown).is_err());
}

#[test]
fn legacy_connection_preferences_decode_through_the_shared_codec() {
    let value: Value =
        serde_json::from_str(r#"{"connection_id":"vercel","model_id":"rust/test1","effort":"high","fast_mode":true}"#)
            .expect("json");
    let preferences = parse_preferences(&value).expect("legacy preferences");
    assert_eq!(preferences.model.as_str(), "rust/test1");
    assert_eq!(preferences.effort.label(), "high");
    assert!(preferences.fast_mode);
}

#[test]
fn legacy_connection_preferences_reject_unknown_identities_and_mixed_fields() {
    for json in [
        r#"{"connection_id":"custom","model_id":"test","effort":"auto","fast_mode":false}"#,
        r#"{"connection_id":"vercel","model_id":"test","model":"other","effort":"auto","fast_mode":false}"#,
        r#"{"connection_id":"vercel","model_id":"test","provider":"codex","effort":"auto","fast_mode":false}"#,
        r#"{"connection_id":"vercel","model_id":"","effort":"auto","fast_mode":false}"#,
    ] {
        let value: Value = serde_json::from_str(json).expect("json");
        assert_eq!(parse_preferences(&value), Err(SessionFormatError::Malformed), "{json}");
    }
}

#[test]
fn legacy_decode_keeps_schema_1_permissions_without_migration() {
    let v1 = SessionPermissions::from_rules_with_version(
        LEGACY_SCHEMA_VERSION,
        generation(3),
        vec![SessionRule::new(
            RuleId::new(generation(1)),
            RuleKey::new(
                RuleKind::StructuredTool,
                RuleIdentity::new(b"structured-tool-v1").expect("an identity"),
            ),
            DisplayIdentity::new("unchanged tool").expect("an identity"),
            ConfirmedDecision::Deny,
            generation(2),
        )],
    )
    .expect("schema 1 rules one session could have issued");
    let mut record = record(&state());
    record.insert("permission_state".to_owned(), {
        let mut stored = permission_state_json(&v1);
        stored.as_object_mut().expect("an object").insert(
            "schema_version".to_owned(),
            Value::from(u64::from(LEGACY_SCHEMA_VERSION)),
        );
        stored
    });

    let decoded = legacy_decoded(&record).expect("legacy contract on read");
    assert_eq!(decoded.permission_state.schema_version(), LEGACY_SCHEMA_VERSION);
    assert_eq!(decoded.permission_state, v1);
}

#[test]
fn schema_1_permission_state_reads_back_and_arrives_as_schema_2() {
    let v1 = SessionPermissions::from_rules_with_version(
        LEGACY_SCHEMA_VERSION,
        generation(3),
        vec![SessionRule::new(
            RuleId::new(generation(1)),
            RuleKey::new(
                RuleKind::StructuredTool,
                RuleIdentity::new(b"structured-tool-v1").expect("an identity"),
            ),
            DisplayIdentity::new("unchanged tool").expect("an identity"),
            ConfirmedDecision::Deny,
            generation(2),
        )],
    )
    .expect("schema 1 rules one session could have issued");
    let mut record = permission_state_json(&v1);
    record.as_object_mut().expect("an object").insert(
        "schema_version".to_owned(),
        Value::from(u64::from(LEGACY_SCHEMA_VERSION)),
    );

    let stored = parse_stored_permission_state(&record).expect("schema 1 on disk");
    assert_eq!(stored.schema_version(), LEGACY_SCHEMA_VERSION);

    let migrated = parse_permission_state(&record).expect("migration on read");
    assert_eq!(migrated.schema_version(), SCHEMA_VERSION);
    assert_eq!(
        migrated,
        SessionPermissions::from_rules(generation(3), v1.rules().to_vec()).expect("the same rules under schema 2")
    );
}

#[test]
fn permission_state_and_recovery_checkpoint_read_back_from_their_byte_records() {
    let permissions = permissions();
    let permission_bytes = encode_permission_state(&permissions).expect("permission state trogonai can write");
    assert_eq!(decode_permission_state(&permission_bytes), Ok(permissions));

    let checkpoint = checkpoint();
    let checkpoint_bytes = encode_recovery_checkpoint(&checkpoint).expect("checkpoint trogonai can write");
    assert_eq!(decode_recovery_checkpoint(&checkpoint_bytes), Ok(checkpoint));

    assert_eq!(
        decode_permission_state(&"x".repeat(MAX_PERMISSION_STATE_BYTES + 1)),
        Err(SessionMetadataError::TooLarge)
    );
    assert_eq!(
        decode_recovery_checkpoint(&"x".repeat(MAX_RECOVERY_CHECKPOINT_BYTES + 1)),
        Err(SessionMetadataError::TooLarge)
    );
}
