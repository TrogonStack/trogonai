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
fn admitted_enqueue_reports_corrupt_retained_state_without_appending_valid_input() {
    use trogonai_harness_agent::portable_journal::{Journal, JournalError};
    let (fixture, id) = admitted_cold_fixture();
    let observed = observed_native(&fixture);
    let journal = JournalId::new(id.as_str()).unwrap();
    let initial = bounded(observed.native.load(&journal, guard_bounds())).unwrap();
    assert!(initial.snapshot.is_none() && initial.events.is_empty());
    assert_eq!(initial.cursor.sequence.get(), 0);
    let provider = Provider::new(ProviderMode::Forbid, &fixture.0);
    let system = configured(
        &fixture.workspace(),
        &fixture.state(),
        provider.clone(),
        true,
    );
    let capability =
        trogonai::JournalCapability::admitted(id.clone(), journal.clone(), observed.clone());
    let queue = bounded(system.intake(&id, capability))
        .expect("provenance setup requires actual valid nonexecuting intake");
    assert_eq!(queue.session_id(), &id);
    let first = trogonai::QueuedInputId::new("valid-input-before-retained-corruption").unwrap();
    let accepted = bounded(queue.enqueue(
        first.clone(),
        "valid bounded text before retained corruption",
    ))
    .expect("provenance setup requires an actual native durable queue acknowledgement");
    assert_eq!(accepted.session, id);
    assert_eq!(accepted.input, first);
    let replayed = bounded(queue.reconnect()).unwrap();
    assert_eq!(replayed.pending_inputs().count(), 1);
    assert_eq!(replayed.pending_inputs().next().unwrap().input.id, first);
    assert!(replayed.history().is_empty() && replayed.open_turn().is_none());
    assert_eq!(observed.counts(), (2, 0));
    let valid = bounded(observed.native.load(&journal, guard_bounds())).unwrap();
    assert_eq!(valid.cursor.epoch, initial.cursor.epoch);
    assert_eq!(
        valid.cursor.sequence.get(),
        initial.cursor.sequence.get() + 1
    );
    assert_eq!(valid.events.len(), 1);
    assert!(valid.snapshot.is_none());

    let invalid_payload = b"{";
    let appended = bounded(
        observed
            .native
            .append(&journal, valid.cursor, invalid_payload),
    )
    .expect("actual native opaque append must durably acknowledge the malformed portable bytes");
    assert_eq!(appended.epoch, valid.cursor.epoch);
    assert_eq!(appended.sequence.get(), valid.cursor.sequence.get() + 1);
    let damaged = bounded(observed.native.load(&journal, guard_bounds())).unwrap();
    assert_eq!(damaged.cursor, appended);
    assert_eq!(damaged.snapshot, valid.snapshot);
    assert_eq!(damaged.events.len(), valid.events.len() + 1);
    assert_eq!(
        &damaged.events[..valid.events.len()],
        valid.events.as_slice()
    );
    assert_eq!(damaged.events.last().unwrap().as_slice(), invalid_payload);
    assert!(
        matches!(
            bounded(Journal::open(observed.native.clone(), journal.clone())),
            Err(JournalError::Invalid)
        ),
        "actual retained bytes must fail portable decoding as Invalid"
    );
    assert!(
        matches!(
            bounded(queue.reconnect()),
            Err(Error::Queue(trogonai::QueueError::InvalidState))
        ),
        "the same retained failure already has an actual public InvalidState observation"
    );
    assert_eq!(
        observed.counts(),
        (2, 0),
        "setup corruption used the real native backend before the protected call"
    );
    assert_eq!(provider.calls(), 0);
    assert!(!fixture.workspace().join("proof.txt").exists());
    let roots = guard_roots(&[&fixture]);
    let before: BTreeMap<_, _> = roots
        .iter()
        .map(|path| (path.clone(), metadata_witness(path)))
        .collect();
    let counts = observed.counts();
    let next = trogonai::QueuedInputId::new("valid-input-after-retained-corruption").unwrap();
    assert_ne!(first, next);
    println!("SDK_INTAKE_PROVENANCE_PREREQUISITES_VERIFIED");
    let result = bounded(queue.enqueue(next, "valid bounded text after retained corruption"));
    assert_eq!(
        observed.counts(),
        counts,
        "retained decoder failure must precede every native mutation or authority attempt"
    );
    assert_eq!(provider.calls(), 0);
    assert_eq!(
        bounded(observed.native.load(&journal, guard_bounds())).unwrap(),
        damaged,
        "valid rejected input must not change any real retained byte or cursor"
    );
    for path in &roots {
        assert_eq!(
            metadata_witness(path),
            before[path],
            "the protected failed enqueue must preserve all native bytes and metadata at {}",
            path.display()
        );
    }
    println!("SDK_INTAKE_PROVENANCE_SIDE_EFFECT_WITNESSES_VERIFIED");
    match result {
        Err(Error::Queue(actual)) => assert_eq!(
            actual,
            trogonai::QueueError::InvalidState,
            "SDK_INTAKE_PROVENANCE_EXPECTED_INVALID_STATE"
        ),
        Err(other) => panic!("SDK_INTAKE_PROVENANCE_EXPECTED_INVALID_STATE: got {other:?}"),
        Ok(_) => panic!(
            "SDK_INTAKE_PROVENANCE_EXPECTED_INVALID_STATE: corrupt retained state accepted valid input"
        ),
    }
}
