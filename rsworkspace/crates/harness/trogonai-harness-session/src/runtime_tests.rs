use super::*;
use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_permissions::session_state::{
    ConfirmedDecision, DisplayIdentity, RuleIdentity, RuleKey, RuleKind, SetRule,
};
use trogonai_harness_types::history::CompactedSummaryHistoryTurn;

fn runtime() -> SessionRuntime {
    SessionRuntime::new(8)
}

fn language(tag: &str) -> ConversationLanguage {
    ConversationLanguage::new(tag).expect("the test names a language")
}

fn assistant(user: &str, reply: &str) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(user), reply)))
}

fn image(id: usize) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/pictures/{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

fn summary(text: &str, removed: usize, count: usize) -> HistoryTurn {
    HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new(text, removed, count))
}

fn allow_bash() -> ConfirmedRuleEvent {
    ConfirmedRuleEvent::Set(SetRule {
        key: RuleKey::new(
            RuleKind::Command,
            RuleIdentity::new(b"bash".as_slice()).expect("a canonical identity"),
        ),
        display_identity: DisplayIdentity::new(b"bash".as_slice()).expect("a display identity"),
        decision: ConfirmedDecision::Allow,
        expected_generation: None,
    })
}

#[test]
fn a_new_session_holds_nothing_and_knows_no_language() {
    let session = runtime();
    assert_eq!(session.history_len(), 0);
    assert_eq!(session.context_history_start(), 0);
    assert!(session.conversation_language().is_undetermined());
    assert!(session.last_assistant_reply().is_none());
    assert!(session.last_summary().is_none());
    assert!(session.web_fetch_artifact_store().is_none());
    assert!(session.web_fetch_artifact_error().is_none());
}

#[test]
fn a_restore_past_the_end_of_the_history_changes_nothing() {
    let mut session = runtime();
    session.append_assistant_history_turn("kept", "kept");

    let restored = RestoredSession::new(language("ja"), vec![assistant("one", "two")]).with_context_history_start(2);
    assert_eq!(session.restore(restored), Err(InvalidContextHistoryStartError));

    assert_eq!(session.history_len(), 1);
    assert_eq!(session.last_assistant_reply(), Some("kept"));
    assert!(session.conversation_language().is_undetermined());
}

#[test]
fn a_restore_brings_back_the_history_the_language_and_the_rules() {
    let mut session = runtime();
    let permissions = SessionPermissions::new()
        .apply(&allow_bash())
        .applied()
        .expect("the rule is set on an empty state");

    let restored = RestoredSession::new(
        language("ja"),
        vec![assistant("one", "first"), assistant("two", "second")],
    )
    .with_context_history_start(1)
    .with_permissions(permissions);
    session.restore(restored).expect("the start is inside");

    assert_eq!(session.history_len(), 2);
    assert_eq!(session.context_history_start(), 1);
    assert_eq!(session.conversation_language().as_str(), "ja");
    assert_eq!(session.permissions().rules().len(), 1);
}

#[test]
fn a_reset_leaves_a_session_as_new() {
    let mut session = runtime();
    session.append_assistant_history_turn("one", "first");
    session.set_conversation_language_from_user_message("こんにちは");
    assert!(session.claim_context_notice("a notice"));
    session.set_permissions(
        SessionPermissions::new()
            .apply(&allow_bash())
            .applied()
            .expect("the rule is set on an empty state"),
    );

    session.reset();

    assert_eq!(session.history_len(), 0);
    assert!(session.conversation_language().is_undetermined());
    assert!(session.permissions().rules().is_empty());
    assert!(session.claim_context_notice("a notice"));
}

#[test]
fn a_notice_is_claimed_once_until_the_claims_are_cleared() {
    let mut session = runtime();
    assert!(session.claim_context_notice("the file is too large"));
    assert!(!session.claim_context_notice("the file is too large"));
    assert!(session.claim_context_notice("another file is too large"));

    session.clear_context_notices();
    assert!(session.claim_context_notice("the file is too large"));
}

#[test]
fn a_confirmed_rule_is_applied_and_a_stale_one_is_not() {
    let mut session = runtime();
    assert_eq!(session.apply_permission_event(&allow_bash()), ApplyStatus::Applied);
    assert_eq!(session.permissions().rules().len(), 1);
    assert_eq!(session.apply_permission_event(&allow_bash()), ApplyStatus::Stale);
    assert_eq!(session.permissions().rules().len(), 1);
}

#[test]
fn a_leading_summary_is_what_the_compaction_counts_read() {
    let mut session = runtime();
    assert_eq!(session.compacted_turn_count(), 0);
    assert_eq!(session.compaction_count(), 0);

    session.append_history_entry(summary("what was said", 4, 2));
    assert_eq!(session.compacted_turn_count(), 4);
    assert_eq!(session.compaction_count(), 2);
    assert_eq!(session.last_summary(), Some("what was said"));
}

#[test]
fn a_summary_that_is_not_leading_does_not_count_as_compaction() {
    let mut session = runtime();
    session.append_assistant_history_turn("one", "first");
    session.append_history_entry(summary("what was said", 4, 2));

    assert_eq!(session.compacted_turn_count(), 0);
    assert_eq!(session.compaction_count(), 0);
    assert_eq!(session.last_summary(), Some("what was said"));
}

#[test]
fn the_last_reply_skips_the_turns_the_model_said_nothing_in() {
    let mut session = runtime();
    session.append_assistant_history_turn("one", "first");
    session.append_assistant_history_turn("two", "");

    assert_eq!(session.last_assistant_reply(), Some("first"));
}

#[test]
fn clearing_the_history_also_moves_the_context_back_to_its_start() {
    let mut session = runtime();
    session.append_assistant_history_turn("one", "first");
    session.append_assistant_history_turn("two", "second");
    session.force_compaction();
    assert_eq!(session.context_history_start(), 1);

    session.clear_history();
    assert_eq!(session.history_len(), 0);
    assert_eq!(session.context_history_start(), 0);
}

#[test]
fn a_session_of_one_turn_has_nothing_to_compact() {
    let mut session = runtime();
    session.append_assistant_history_turn("one", "first");
    session.force_compaction();
    assert_eq!(session.context_history_start(), 0);
}

#[test]
fn the_context_history_summarizes_what_the_start_left_behind() {
    let mut session = runtime();
    session.append_assistant_history_turn("one", "first");
    session.append_assistant_history_turn("two", "second");
    session.force_compaction();

    let context = session.snapshot_context_history();
    assert_eq!(context.len(), 2);
    assert!(matches!(context[0], HistoryTurn::CompactedSummary(_)));
    assert_eq!(context[1].assistant_text(), Some("second"));
    assert_eq!(session.history_len(), 2);
}

#[test]
fn a_history_snapshot_is_a_copy_the_session_no_longer_owns() {
    let mut session = runtime();
    session.append_assistant_history_turn("one", "first");

    let mut snapshot = session.snapshot_history();
    snapshot.clear();
    assert_eq!(session.history_len(), 1);
}

#[test]
fn shared_history_is_copy_on_write_across_a_fork() {
    let mut parent = runtime();
    parent.append_assistant_history_turn("one", "first");
    let shared = parent.shared_history();
    let mut child = runtime();
    child
        .restore_shared_history(Arc::clone(&shared), 0)
        .expect("valid context start");
    assert!(Arc::ptr_eq(&parent.shared_history(), &child.shared_history()));

    child.append_assistant_history_turn("two", "second");

    assert_eq!(parent.history_len(), 1);
    assert_eq!(child.history_len(), 2);
    assert!(!Arc::ptr_eq(&parent.shared_history(), &child.shared_history()));
}

#[test]
fn the_language_is_settled_from_what_a_user_said() {
    let mut session = runtime();
    session.set_conversation_language_from_user_message("こんにちは");
    assert_eq!(session.conversation_language().as_str(), "ja");

    session.set_conversation_language_from_user_message("1234");
    assert_eq!(session.conversation_language().as_str(), "ja");
}

#[test]
fn an_artifact_directory_that_opens_is_the_one_the_session_writes_into() {
    let mut session = runtime();
    let dir = PrivateStore::new(MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR));
    block_on(session.configure_web_fetch_artifacts(&dir, "/sessions/one"));

    let store = session.web_fetch_artifact_store().expect("the directory opened");
    assert_eq!(store.id(), "/sessions/one/artifacts/web-fetch");
    assert!(session.web_fetch_artifact_error().is_none());
    assert!(session.web_fetch_artifact_store_mut().is_some());

    session.clear_web_fetch_artifacts();
    assert!(session.web_fetch_artifact_store().is_none());
}

#[test]
fn the_image_catalog_covers_the_history_and_the_turn_being_typed() {
    let mut session = runtime();
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("look"), "looking");
    turn.user.images = vec![image(1)];
    session.append_history_entry(HistoryTurn::Assistant(Box::new(turn)));

    let catalog = session
        .snapshot_image_catalog(&[image(2)])
        .expect("the ids are distinct and non-zero");
    assert_eq!(catalog.len(), 2);
}
