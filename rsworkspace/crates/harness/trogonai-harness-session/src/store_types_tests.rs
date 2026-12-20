use super::*;

fn session_id(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a well-formed session id")
}

fn summary(raw: &str) -> SessionSummary {
    SessionSummary::new(
        session_id(raw),
        UnixMillis::new(1_700_000_000_000),
        UnixMillis::new(1_700_000_060_000),
        4,
    )
}

#[test]
fn nothing_a_caller_leaves_out_lets_a_large_legacy_session_through() {
    let resuming = ResumeOptions::default();
    let migrating = MigrationOptions::default();

    assert!(!resuming.allow_large_legacy);
    assert!(!migrating.allow_large);
    assert!(resuming.seed_preferences.is_none());
    assert!(migrating.seed_preferences.is_none());
}

#[test]
fn a_resume_and_a_migration_write_the_log_the_same_way_by_default() {
    let resuming = ResumeOptions::default();
    let migrating = MigrationOptions::default();

    assert_eq!(resuming.log.commit_lock_deadline, migrating.log.commit_lock_deadline);
    assert_eq!(resuming.log.session_lock_deadline, migrating.log.session_lock_deadline);
    assert!(resuming.log.resolve_authority_intent);
}

#[test]
fn a_session_nobody_has_titled_is_still_called_something() {
    assert_eq!(summary("s1").display_title(), FALLBACK_TITLE);
}

#[test]
fn a_session_that_was_titled_is_called_that() {
    let mut titled = summary("s1");
    titled.title = Some("Porting the gateway".to_owned());
    titled.display_metadata_present = true;

    assert_eq!(titled.display_title(), "Porting the gateway");
}

#[test]
fn a_session_with_no_metadata_is_told_apart_from_one_titled_the_fallback() {
    let untouched = summary("s1");

    let mut written = summary("s2");
    written.title = Some(FALLBACK_TITLE.to_owned());
    written.display_metadata_present = true;

    assert_eq!(untouched.display_title(), written.display_title());
    assert!(!untouched.display_metadata_present);
    assert!(written.display_metadata_present);
}

#[test]
fn a_new_session_is_in_no_language_and_owns_no_background_work() {
    let fresh = summary("s1");

    assert!(fresh.conversation_language.is_undetermined());
    assert!(!fresh.has_managed_children);
    assert!(!fresh.has_checkpoint);
    assert!(fresh.workspace_root.is_none());
    assert!(fresh.preview.is_none());
}

#[test]
fn checkpoint_only_summaries_are_resumable_without_changing_turn_counts() {
    let mut checkpointed = summary("s1");
    checkpointed.history_len = 0;
    checkpointed.has_checkpoint = true;

    assert!(checkpointed.has_resumable_content());
    assert_eq!(checkpointed.history_len, 0);
}

#[test]
fn a_summary_with_no_turns_no_checkpoint_and_no_managed_children_is_not_resumable() {
    let mut empty = summary("s1");
    empty.history_len = 0;

    assert!(!empty.has_resumable_content());
}

#[test]
fn a_turnless_session_somebody_named_is_resumable() {
    let mut named = summary("s1");
    named.history_len = 0;
    named.display_metadata_present = true;
    named.title = Some("Plans".to_owned());

    assert!(named.is_named_without_turns());
    assert!(named.has_resumable_content());
}

#[test]
fn a_blank_or_unrecorded_title_does_not_make_a_turnless_session_resumable() {
    let mut blank = summary("s1");
    blank.history_len = 0;
    blank.display_metadata_present = true;
    blank.title = Some("  ".to_owned());
    let mut unrecorded = summary("s2");
    unrecorded.history_len = 0;
    unrecorded.display_metadata_present = false;
    unrecorded.title = Some("Plans".to_owned());
    let mut fallback = summary("s3");
    fallback.history_len = 0;
    fallback.display_metadata_present = true;
    fallback.title = Some(FALLBACK_TITLE.to_owned());

    assert!(!blank.has_resumable_content());
    assert!(!unrecorded.has_resumable_content());
    assert!(!fallback.has_resumable_content());
}

#[test]
fn a_listing_starts_empty_rather_than_starting_wrong() {
    let page = SessionListPage::default();

    assert!(page.summaries.is_empty());
    assert!(!page.has_more);
    assert_eq!(page.skipped_invalid, 0);
    assert_eq!(SessionListScope::default(), SessionListScope::CurrentWorkspace);
}

#[test]
fn only_the_conversation_format_counts_as_current() {
    assert!(StorageFormat::Conversation.is_current());
    assert!(!StorageFormat::SchemaV3.is_current());
    assert!(!StorageFormat::LegacyV1.is_current());
    assert!(!StorageFormat::LegacyV2.is_current());
}

#[test]
fn a_finding_that_is_not_about_a_size_carries_no_size() {
    let finding = DoctorDiagnostic::new(session_id("s1"), DoctorIssueKind::MissingAuthority);

    assert_eq!(finding.bytes, None);
    assert_eq!(finding.growth_bytes, None);
    assert_eq!(finding.growth_frames, None);
}

#[test]
fn a_finding_about_an_empty_file_says_zero_rather_than_saying_nothing() {
    let finding = DoctorDiagnostic::new(session_id("s1"), DoctorIssueKind::CanonicalLogLarge).with_bytes(0);

    assert_eq!(finding.bytes, Some(0));
}

#[test]
fn a_growth_finding_carries_both_halves_of_what_grew() {
    let finding = DoctorDiagnostic::new(session_id("s1"), DoctorIssueKind::CanonicalLogCompactionOverdue)
        .with_growth(64 * 1024, 8192);

    assert_eq!(finding.growth_bytes, Some(64 * 1024));
    assert_eq!(finding.growth_frames, Some(8192));
}

#[test]
fn an_inspection_that_ran_to_the_end_says_so() {
    let result = DoctorInspectionResult::default();

    assert!(!result.truncated);
    assert_eq!(result.inspected_count, 0);
}

#[test]
fn the_compaction_thresholds_are_the_ones_the_contract_shipped() {
    let options = DoctorInspectionOptions::default();

    assert_eq!(options.compaction_frame_threshold, 4096);
    assert_eq!(options.compaction_byte_threshold, 128 * 1024 * 1024);
}

#[test]
fn a_recovery_that_said_nothing_about_its_artifacts_claims_the_least() {
    assert_eq!(SessionRecoveryStatus::default(), SessionRecoveryStatus::Recovered);
}
