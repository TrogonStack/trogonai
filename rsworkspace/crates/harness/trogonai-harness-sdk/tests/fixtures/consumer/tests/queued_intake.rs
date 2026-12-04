//! Fresh-process durable intake over the real native SDK and journal.

#[path = "support/queued_intake.rs"]
mod intake;
use intake::*;

#[test]
#[ignore = "owned child selected by the public native persistence tests"]
fn completed_session_child() {
    completed_session_child_main();
}

#[test]
fn identified_native_intake_survives_lost_reply_and_reconnects_without_execution() {
    use trogonai_harness_host::journal::{JournalId, JournalStore, LoadBounds};
    let fixture = Fixture::new();
    let id = fixture.create();
    child(
        &fixture,
        "reopen",
        Some(&id),
        &fixture.state(),
        &fixture.workspace(),
    );
    std::fs::remove_file(fixture.workspace().join("proof.txt")).unwrap();
    let canonical = metadata_witness(&fixture.state());
    let workspace = metadata_witness(&fixture.workspace());
    let store = native_journal_store(&fixture.0.join("journal"));
    let journal = JournalId::new(id.as_str()).unwrap();
    let baseline =
        bounded(store.load(&journal, LoadBounds::new(1024 * 1024, 512).unwrap())).unwrap();
    assert!(baseline.snapshot.is_none() && baseline.events.is_empty());
    assert_eq!(baseline.cursor.sequence.get(), 0);
    let lost_response = child(
        &fixture,
        "queued-lost-reply",
        Some(&id),
        &fixture.state(),
        &fixture.workspace(),
    );
    assert!(lost_response.contains(VERIFIED));
    assert_eq!(
        std::fs::read(fixture.0.join("queued-acknowledged.boundary")).unwrap(),
        b"ack-future-returned"
    );
    let accepted =
        bounded(store.load(&journal, LoadBounds::new(1024 * 1024, 512).unwrap())).unwrap();
    assert_eq!(
        accepted.cursor.epoch, baseline.cursor.epoch,
        "intake must not acquire a claim"
    );
    assert_eq!(
        accepted.cursor.sequence.get(),
        baseline.cursor.sequence.get() + 1
    );
    assert!(accepted.snapshot.is_none());
    assert_eq!(accepted.events.len(), 1);
    let decoded = bounded(trogonai_harness_agent::portable_journal::Journal::open(
        store.clone(),
        journal.clone(),
    ))
    .unwrap();
    assert_eq!(decoded.state().inputs().len(), 1);
    assert_eq!(decoded.state().pending_inputs().count(), 1);
    assert!(decoded.state().history().is_empty() && decoded.state().open_turn().is_none());
    let retained = decoded.state().pending_inputs().next().unwrap();
    assert_eq!(retained.input.id.as_str(), QUEUED_INPUT);
    assert_eq!(
        retained.input.kind,
        trogonai_harness_agent::portable_journal::InputKind::FollowUp
    );
    assert!(retained.input.operation.is_none());
    let journal_before = metadata_witness(&fixture.0.join("journal"));
    let direct =
        trogonai_harness_acp::worker_handoff::WorkerInbox::new(store.clone(), journal.clone());
    assert_eq!(
        bounded(direct.enqueue(
            trogonai::QueuedInputId::new(QUEUED_INPUT).unwrap(),
            QUEUED_TEXT,
            &[]
        ))
        .unwrap()
        .as_str(),
        QUEUED_INPUT
    );
    assert_eq!(metadata_witness(&fixture.0.join("journal")), journal_before);
    child(
        &fixture,
        "queued-reconnect-retry",
        Some(&id),
        &fixture.state(),
        &fixture.workspace(),
    );
    let after = bounded(store.load(&journal, LoadBounds::new(1024 * 1024, 512).unwrap())).unwrap();
    assert_eq!(accepted, after);
    assert_eq!(metadata_witness(&fixture.0.join("journal")), journal_before);
    assert_eq!(metadata_witness(&fixture.state()), canonical);
    assert_eq!(metadata_witness(&fixture.workspace()), workspace);
}

#[test]
fn cold_intake_refuses_malformed_metadata_before_native_journal_writes() {
    let (fixture, id) = admitted_cold_fixture();
    std::fs::write(
        fixture.state().join(id.as_str()).join("session.json"),
        [0xff],
    )
    .unwrap();
    child(
        &fixture,
        "invalid",
        Some(&id),
        &fixture.state(),
        &fixture.workspace(),
    );
    let observed = observed_native(&fixture);
    let journal = JournalId::new(id.as_str()).unwrap();
    let load = bounded(observed.native.load(&journal, guard_bounds())).unwrap();
    assert!(load.snapshot.is_none() && load.events.is_empty() && load.cursor.sequence.get() == 0);
    let provider = Provider::new(ProviderMode::Forbid, &fixture.0);
    let system = configured(
        &fixture.workspace(),
        &fixture.state(),
        provider.clone(),
        true,
    );
    require_guard_refusal(IntakeGuard {
        case: "malformed-metadata",
        fixture: &fixture,
        system,
        provider,
        id: &id,
        journal,
        observed,
        expected: trogonai::QueueError::InvalidState,
        roots: guard_roots(&[&fixture]),
    });
}

#[test]
fn cold_intake_refuses_aliased_identity_before_native_journal_writes() {
    let (fixture, id) = admitted_cold_fixture();
    let alias = SessionId::new("aliased-intake-canonical").unwrap();
    copy_tree(
        &fixture.state().join(id.as_str()),
        &fixture.state().join(alias.as_str()),
    );
    child(
        &fixture,
        "invalid",
        Some(&alias),
        &fixture.state(),
        &fixture.workspace(),
    );
    let observed = observed_native(&fixture);
    let journal = JournalId::new(alias.as_str()).unwrap();
    let load = bounded(observed.native.load(&journal, guard_bounds())).unwrap();
    assert!(load.snapshot.is_none() && load.events.is_empty() && load.cursor.sequence.get() == 0);
    let provider = Provider::new(ProviderMode::Forbid, &fixture.0);
    let system = configured(
        &fixture.workspace(),
        &fixture.state(),
        provider.clone(),
        true,
    );
    require_guard_refusal(IntakeGuard {
        case: "aliased-identity",
        fixture: &fixture,
        system,
        provider,
        id: &alias,
        journal,
        observed,
        expected: trogonai::QueueError::InvalidState,
        roots: guard_roots(&[&fixture]),
    });
}

#[test]
fn cold_intake_refuses_unsupported_saved_preferences_before_native_journal_writes() {
    for speed in [SavedSpeed::Fast, SavedSpeed::Premium] {
        let (fixture, id) = admitted_cold_fixture();
        store_authentic_saved_speed(&fixture, &id, speed);
        let stored = guard_canonical_state(&fixture, &id);
        assert_ne!(
            stored.preferences,
            trogonai_harness_session::durable_state::DurableSessionPreferences::new(
                ModelId::new("gpt-4").unwrap()
            )
        );
        let observed = observed_native(&fixture);
        let journal = JournalId::new(id.as_str()).unwrap();
        let load = bounded(observed.native.load(&journal, guard_bounds())).unwrap();
        assert!(
            load.snapshot.is_none() && load.events.is_empty() && load.cursor.sequence.get() == 0
        );
        let provider = Provider::new(ProviderMode::Forbid, &fixture.0);
        let system = configured(
            &fixture.workspace(),
            &fixture.state(),
            provider.clone(),
            true,
        );
        require_guard_refusal(IntakeGuard {
            case: "unsupported-saved-preferences",
            fixture: &fixture,
            system,
            provider,
            id: &id,
            journal,
            observed,
            expected: trogonai::QueueError::InvalidState,
            roots: guard_roots(&[&fixture]),
        });
    }
}

#[test]
fn cold_intake_refuses_a_wrong_model_before_native_journal_writes() {
    let (fixture, id) = admitted_cold_fixture();
    let observed = observed_native(&fixture);
    let journal = JournalId::new(id.as_str()).unwrap();
    let load = bounded(observed.native.load(&journal, guard_bounds())).unwrap();
    assert!(load.snapshot.is_none() && load.events.is_empty() && load.cursor.sequence.get() == 0);
    let provider = Provider::new(ProviderMode::Forbid, &fixture.0);
    let system = System::builder()
        .host(
            LocalHost::durable_read_only(fixture.workspace(), fixture.state())
                .unwrap()
                .profile()
                .unwrap(),
        )
        .model(ModelId::new("different-intake-model").unwrap())
        .provider(provider.clone())
        .build()
        .unwrap();
    require_guard_refusal(IntakeGuard {
        case: "wrong-model",
        fixture: &fixture,
        system,
        provider,
        id: &id,
        journal,
        observed,
        expected: trogonai::QueueError::BindingMismatch,
        roots: guard_roots(&[&fixture]),
    });
}

#[test]
fn cold_intake_refuses_a_wrong_workspace_before_native_journal_writes() {
    let (fixture, id) = admitted_cold_fixture();
    let other_workspace = fixture.0.join("other-guard-workspace");
    private_directory(&other_workspace);
    let observed = observed_native(&fixture);
    let journal = JournalId::new(id.as_str()).unwrap();
    let load = bounded(observed.native.load(&journal, guard_bounds())).unwrap();
    assert!(load.snapshot.is_none() && load.events.is_empty() && load.cursor.sequence.get() == 0);
    let provider = Provider::new(ProviderMode::Forbid, &fixture.0);
    let system = configured(&other_workspace, &fixture.state(), provider.clone(), true);
    let mut roots = guard_roots(&[&fixture]);
    roots.push(other_workspace);
    require_guard_refusal(IntakeGuard {
        case: "wrong-workspace",
        fixture: &fixture,
        system,
        provider,
        id: &id,
        journal,
        observed,
        expected: trogonai::QueueError::BindingMismatch,
        roots,
    });
}

#[test]
fn intake_refuses_a_swapped_native_journal_binding_without_side_effects() {
    let (fixture, id) = admitted_cold_fixture();
    let (other, other_id) = admitted_cold_fixture();
    assert_ne!(id, other_id);
    let observed = observed_native(&other);
    let wrong_journal = JournalId::new(other_id.as_str()).unwrap();
    let inbox = trogonai_harness_acp::worker_handoff::WorkerInbox::new(
        observed.native.clone(),
        wrong_journal.clone(),
    );
    let retained = trogonai::QueuedInputId::new("other-native-session-input").unwrap();
    bounded(inbox.enqueue(
        retained.clone(),
        "input owned by the other native session",
        &[],
    ))
    .unwrap();
    let other_state = bounded(inbox.reconnect()).unwrap();
    assert_eq!(other_state.pending_inputs().count(), 1);
    assert_eq!(
        other_state.pending_inputs().next().unwrap().input.id,
        retained
    );
    assert!(other_state.history().is_empty() && other_state.open_turn().is_none());
    let provider = Provider::new(ProviderMode::Forbid, &fixture.0);
    let system = configured(
        &fixture.workspace(),
        &fixture.state(),
        provider.clone(),
        true,
    );
    require_guard_refusal(IntakeGuard {
        case: "swapped-native-journal",
        fixture: &fixture,
        system,
        provider,
        id: &id,
        journal: wrong_journal,
        observed,
        expected: trogonai::QueueError::BindingMismatch,
        roots: guard_roots(&[&fixture, &other]),
    });
}

#[test]
fn intake_refuses_another_canonical_history_without_repair_or_native_side_effects() {
    use trogonai_harness_agent::portable_journal::{Journal, JournalEvent};
    let (fixture, id) = admitted_cold_fixture();
    let other = Fixture::new();
    std::fs::write(
        other.workspace().join("proof.txt"),
        format!("{SENTINEL}\nforeign-canonical-evidence"),
    )
    .unwrap();
    let other_id = other.create();
    assert_ne!(id, other_id);
    child(
        &other,
        "reopen",
        Some(&other_id),
        &other.state(),
        &other.workspace(),
    );
    std::fs::remove_file(other.workspace().join("proof.txt")).unwrap();
    child(
        &other,
        "continue",
        Some(&other_id),
        &other.state(),
        &other.workspace(),
    );
    let canonical = guard_canonical_state(&fixture, &id);
    let foreign = guard_canonical_state(&other, &other_id);
    assert_ne!(canonical.history.turns(), foreign.history.turns());
    let observed = observed_native(&fixture);
    let journal = JournalId::new(id.as_str()).unwrap();
    let mut seeded = bounded(Journal::open(observed.native.clone(), journal.clone())).unwrap();
    assert!(seeded.state().history().is_empty());
    bounded(seeded.append(JournalEvent::HistoryReplaced(
        foreign.history.turns().to_vec(),
    )))
    .unwrap();
    assert_eq!(seeded.state().history(), foreign.history.turns());
    assert!(
        seeded
            .state()
            .authenticates_history(foreign.history.turns(), foreign.history.context_start())
    );
    assert!(
        !seeded
            .state()
            .authenticates_history(canonical.history.turns(), canonical.history.context_start()),
        "actual foreign history must not be a legitimate lagged canonical prefix"
    );
    let inbox = trogonai_harness_acp::worker_handoff::WorkerInbox::new(
        observed.native.clone(),
        journal.clone(),
    );
    let retained = trogonai::QueuedInputId::new("retained-before-history-refusal").unwrap();
    bounded(inbox.enqueue(
        retained.clone(),
        "preserve this acknowledged input on history refusal",
        &[],
    ))
    .unwrap();
    let actual = bounded(Journal::open(observed.native.clone(), journal.clone())).unwrap();
    assert_eq!(actual.state().history(), foreign.history.turns());
    assert_eq!(
        actual.state().pending_inputs().next().unwrap().input.id,
        retained
    );
    assert!(actual.state().open_turn().is_none());
    let provider = Provider::new(ProviderMode::Forbid, &fixture.0);
    let system = configured(
        &fixture.workspace(),
        &fixture.state(),
        provider.clone(),
        true,
    );
    require_guard_refusal(IntakeGuard {
        case: "canonical-history-mismatch",
        fixture: &fixture,
        system,
        provider,
        id: &id,
        journal,
        observed,
        expected: trogonai::QueueError::BindingMismatch,
        roots: guard_roots(&[&fixture, &other]),
    });
}
