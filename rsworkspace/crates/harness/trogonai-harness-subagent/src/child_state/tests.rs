use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::Mode as FileMode;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::Mode as HoldMode;
use trogonai_harness_session::child_store::SessionChildCapability;
use trogonai_harness_types::SessionId;

use super::*;

fn parent() -> &'static str {
    "01J00000000000000000000000"
}

fn session(id: &str) -> SessionId {
    SessionId::new(id).expect("a session id")
}

const SESSION_PATH: &str = "sessions/01J00000000000000000000000";

fn held() -> SessionChildCapability {
    let root = MemoryPrivateDir::new();
    root.put_dir("subagent", FileMode::PRIVATE_DIR);
    block_on(SessionChildCapability::init_subagent_control(
        root as Arc<dyn PrivateDirHandle>,
        SESSION_PATH,
        HoldMode::Writable,
    ))
    .expect("a session directory trogonai may hold")
}

fn child() -> &'static str {
    "01J00000000000000000000001"
}

fn active(id: &str, message: &str) -> ActiveWork {
    ActiveWork {
        id: id.to_owned(),
        request_fingerprint: ContentHash::from_bytes([0; 32]),
        message: message.to_owned(),
        root_user_intent_context: String::new(),
        root_user_messages: Vec::new(),
        root_user_evidence_complete: false,
        permission_mode: PermissionMode::Yolo,
        created_at_ms: 1,
    }
}

#[test]
fn subagent_failure_state_survives_reload_and_is_replaced_only_by_matching_work() {
    let mut registry = Registry::new(parent()).expect("registry");
    let work = active("r-work", "review");
    registry
        .append_persistent(child(), "reviewer", "", work)
        .expect("append");
    let failure = ModelFailureDiagnostic::new("agent_turn_failed: SessionCommitFailed");
    assert_eq!(
        registry.finish(child(), "other", WorkOutcome::Failed, Some(failure.clone())),
        Err(RegistryError::StaleWork)
    );
    registry
        .finish(child(), "r-work", WorkOutcome::Failed, Some(failure.clone()))
        .expect("finish");
    let encoded = render_registry(&registry).expect("render");
    let restored = parse_registry(&encoded, parent()).expect("parse");
    assert_eq!(
        restored.children[0]
            .last_failure
            .as_ref()
            .map(ModelFailureDiagnostic::as_str),
        Some(failure.as_str())
    );

    let replacement = active("s-work", "review");
    registry
        .start_persistent_work("reviewer", None, replacement)
        .expect("restart");
    assert_eq!(
        registry.finish(child(), "r-work", WorkOutcome::Failed, Some(failure.clone())),
        Err(RegistryError::StaleWork)
    );
    registry
        .finish(child(), "s-work", WorkOutcome::Completed, None)
        .expect("finish second");
    assert!(registry.find_by_id(child()).expect("child").last_failure.is_none());
}

#[test]
fn subagent_failure_codec_reads_historical_absence_and_rejects_invalid_detail() {
    let legacy = concat!(
        r#"{"schema_version":1,"parent_id":"01J00000000000000000000000","generation":1,"children":[{"#,
        r#""id":"01J00000000000000000000001","kind":"one_off","persistent":null,"phase":"finished","#,
        r#""work_generation":1,"active":null,"last_work_id":"r-work","#,
        r#""last_request_fingerprint":"0000000000000000000000000000000000000000000000000000000000000000","#,
        r#""last_outcome":"failed"}]}"#
    );
    let restored = parse_registry(legacy, parent()).expect("legacy");
    assert!(restored.children[0].last_failure.is_none());
    let encoded = render_registry(&restored).expect("render");
    for bad in [
        "x".repeat(ModelFailureDiagnostic::MAX_BYTES + 1),
        "unsafe\x1b[31m".to_owned(),
    ] {
        let mut parsed: serde_json::Value = serde_json::from_str(&encoded).expect("json");
        parsed["children"][0]["last_failure"] = bad.clone().into();
        let invalid = serde_json::to_string(&parsed).expect("json");
        assert_eq!(
            parse_registry(&invalid, parent()),
            Err(RegistryCodecError::InvalidState)
        );
    }
    let mut parsed: serde_json::Value = serde_json::from_str(&encoded).expect("json");
    parsed["schema_version"] = 99.into();
    let future = serde_json::to_string(&parsed).expect("json");
    assert_eq!(
        parse_registry(&future, parent()),
        Err(RegistryCodecError::UnsupportedSchema)
    );
}

#[test]
fn parent_child_state_round_trips_only_required_delegation_state() {
    let mut registry = Registry::new(parent()).expect("registry");
    registry
        .append_persistent(
            child(),
            "reviewer",
            "Review carefully.",
            active("r-work", "review this"),
        )
        .expect("append");
    let encoded = render_registry(&registry).expect("render");
    assert!(!encoded.contains("relationship"));
    assert!(!encoded.contains("notification"));
    assert!(!encoded.contains("cursor"));
    let decoded = parse_registry(&encoded, parent()).expect("parse");
    assert_eq!(decoded.children.len(), 1);
    assert_eq!(decoded.children[0].agent_name(), Some("reviewer"));
    assert_eq!(decoded.children[0].instructions(), "Review carefully.");
    assert_eq!(decoded.children[0].phase, Phase::Running);
}

#[test]
fn interrupted_active_work_clears_ownership_and_remains_round_trippable() {
    let mut registry = Registry::new(parent()).expect("registry");
    registry
        .append_persistent(
            child(),
            "reviewer",
            "Review carefully.",
            ActiveWork {
                request_fingerprint: ContentHash::from_bytes([7; 32]),
                ..active("r-work", "review this")
            },
        )
        .expect("append");
    registry.interrupt_active();
    let child_record = registry.find_by_id(child()).expect("child");
    assert_eq!(child_record.phase, Phase::Interrupted);
    assert!(child_record.active.is_none());
    assert_eq!(child_record.last_work_id.as_deref(), Some("r-work"));
    assert_eq!(
        child_record.last_request_fingerprint,
        Some(ContentHash::from_bytes([7; 32]))
    );
    assert_eq!(child_record.last_outcome, Some(WorkOutcome::Interrupted));
    let encoded = render_registry(&registry).expect("render");
    let decoded = parse_registry(&encoded, parent()).expect("parse");
    assert_eq!(decoded.children[0].phase, Phase::Interrupted);
    assert!(decoded.children[0].active.is_none());
}

#[test]
fn invalid_registry_state_returns_an_error_without_duplicate_cleanup() {
    let invalid = concat!(
        r#"{"schema_version":1,"parent_id":"01J00000000000000000000000","generation":1,"children":[{"#,
        r#""id":"01J00000000000000000000001","kind":"persistent","persistent":{"agent":"reviewer","instructions":""},"#,
        r#""phase":"interrupted","work_generation":1,"active":{"id":"r-work","#,
        r#""request_fingerprint":"0000000000000000000000000000000000000000000000000000000000000000","#,
        r#""message":"review","root_user_intent_context":"","root_user_messages":[],"#,
        r#""root_user_evidence_complete":true,"permission_mode":"auto","created_at_ms":1},"#,
        r#""last_work_id":null,"last_request_fingerprint":null,"last_outcome":null}]}"#
    );
    assert_eq!(parse_registry(invalid, parent()), Err(RegistryCodecError::InvalidState));
}

#[test]
fn the_session_holds_a_registry_it_reads_back() {
    let mut capability = held();
    let mut store = Store::new(&mut capability, session(parent()));
    let empty = block_on(store.load()).expect("an empty registry");
    assert!(empty.children.is_empty());
    let mut registry = Registry::new(parent()).expect("registry");
    registry
        .append_persistent(
            child(),
            "reviewer",
            "Review carefully.",
            active("r-work", "review this"),
        )
        .expect("append");
    block_on(store.save(&registry)).expect("a filed registry");
    let restored = block_on(store.load()).expect("a restored registry");
    assert_eq!(restored, registry);
}

#[test]
fn the_session_refuses_another_parents_registry() {
    let mut capability = held();
    let mut registry = Registry::new(parent()).expect("registry");
    registry
        .append_one_off(child(), active("r-work", "review"))
        .expect("append");
    let mut store = Store::new(&mut capability, session("01J00000000000000000000099"));
    assert_eq!(block_on(store.save(&registry)), Err(StoreSaveError::IdentityMismatch));
}

#[test]
fn a_registry_filed_for_another_parent_does_not_read_back() {
    let mut capability = held();
    let mut registry = Registry::new(parent()).expect("registry");
    registry
        .append_one_off(child(), active("r-work", "review"))
        .expect("append");
    block_on(Store::new(&mut capability, session(parent())).save(&registry)).expect("a filed registry");
    let mut other = Store::new(&mut capability, session("01J00000000000000000000099"));
    assert_eq!(block_on(other.load()), Err(StoreLoadError::Invalid));
}

#[test]
fn persistent_state_derives_create_continue_busy_and_terminal_transitions() {
    let mut registry = Registry::new(parent()).expect("registry");
    registry
        .append_persistent(child(), "reviewer", "Review carefully.", active("r-work", "first"))
        .expect("append");
    assert_eq!(
        registry.start_persistent_work(
            "reviewer",
            Some("Must not replace while busy."),
            active("r-work", "first")
        ),
        Err(RegistryError::ChildBusy)
    );
    assert_eq!(
        registry.find_by_id(child()).expect("child").instructions(),
        "Review carefully."
    );
    registry
        .finish(child(), "r-work", WorkOutcome::Completed, None)
        .expect("finish");
    registry
        .start_persistent_work("reviewer", None, active("s-work", "second"))
        .expect("second");
    let child_record = registry.find_by_id(child()).expect("child");
    assert_eq!(child_record.phase, Phase::Running);
    assert_eq!(child_record.work_generation, 2);
    assert_eq!(child_record.instructions(), "Review carefully.");
    registry
        .finish(child(), "s-work", WorkOutcome::Completed, None)
        .expect("finish second");
    registry
        .start_persistent_work("reviewer", Some("Audit security only."), active("t-work", "third"))
        .expect("replace instructions");
    assert_eq!(
        registry.find_by_id(child()).expect("child").instructions(),
        "Audit security only."
    );
}
