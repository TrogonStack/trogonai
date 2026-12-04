use std::num::NonZeroU64;

use super::*;

fn cursor(segment: u64, offset: u64) -> RawCursor {
    RawCursor::new(NonZeroU64::new(segment).expect("a segment that is not zero"), offset)
}

fn event(id: u64) -> DurableEvent {
    DurableEvent {
        id,
        kind: HostEvent::Lifecycle,
        lifecycle: Lifecycle::Running,
        cursor: cursor(1, 0),
        created_at_ms: 1_000,
    }
}

#[test]
fn a_durable_event_writes_down_as_flat_json() {
    let written = serde_json::to_value(event(3)).expect("an event writes down");
    assert_eq!(
        written,
        serde_json::json!({
            "id": 3,
            "kind": "lifecycle",
            "lifecycle": "running",
            "cursor": {"segment": 1, "offset": 0},
            "created_at_ms": 1000,
        })
    );
}

#[test]
fn an_event_id_of_zero_is_refused() {
    assert_eq!(event(0).validate(), Err(InvalidDurableEventError));
}

#[test]
fn a_well_formed_event_validates() {
    assert_eq!(event(1).validate(), Ok(()));
}

fn journal_file(file_id: u64, start: u64, end: u64, payload_bytes: u64) -> JournalFile {
    JournalFile {
        file_id,
        range: crate::cursor::RawRange::new(cursor(1, start), cursor(1, end)).expect("a range that runs forward"),
        payload_bytes,
        checksum: CheckpointChecksum::of(b"payload"),
    }
}

#[test]
fn a_journal_file_writes_down_with_its_range_and_checksum() {
    let written = serde_json::to_value(journal_file(1, 0, 10, 10)).expect("a journal file writes down");
    assert_eq!(written["file_id"], serde_json::json!(1));
    assert_eq!(
        written["range"],
        serde_json::json!({
            "start": {"segment": 1, "offset": 0},
            "end": {"segment": 1, "offset": 10},
        })
    );
    assert_eq!(written["payload_bytes"], serde_json::json!(10));
}

#[test]
fn a_journal_file_id_of_zero_is_refused() {
    assert_eq!(journal_file(0, 0, 10, 10).validate(), Err(InvalidJournalFileError));
}

#[test]
fn a_journal_file_whose_payload_length_disagrees_with_its_range_is_refused() {
    assert_eq!(journal_file(1, 0, 10, 9).validate(), Err(InvalidJournalFileError));
}

#[test]
fn a_journal_file_validates_when_its_range_and_length_agree() {
    assert_eq!(journal_file(1, 0, 10, 10).validate(), Ok(()));
}

#[test]
fn an_event_wire_writes_its_schema_version_and_event() {
    let wire = EventWire {
        schema_version: EVENT_SCHEMA_VERSION,
        event: event(1),
    };
    let written = serde_json::to_value(wire).expect("an event wire writes down");
    assert_eq!(written["schema_version"], serde_json::json!(1));
    assert_eq!(written["event"]["id"], serde_json::json!(1));
}

#[test]
fn an_event_wire_defaults_its_schema_version_when_absent() {
    let read: EventWire = serde_json::from_value(serde_json::json!({"event": {
        "id": 1,
        "kind": "output",
        "lifecycle": "running",
        "cursor": {"segment": 1, "offset": 0},
        "created_at_ms": 0,
    }}))
    .expect("a schema version defaults when absent");
    assert_eq!(read.schema_version, EVENT_SCHEMA_VERSION);
}

fn close_transaction() -> CloseTransaction {
    CloseTransaction {
        schema_version: CLOSE_TRANSACTION_SCHEMA_VERSION,
        updated_at_ms: 1,
        initiator_verifier: None,
        authority_generation: AuthorityGeneration::first(),
        authority_event: DurableEvent {
            kind: HostEvent::AuthorityRevoked,
            ..event(1)
        },
        lifecycle_event: None,
    }
}

#[test]
fn a_close_transaction_with_only_an_authority_event_validates() {
    assert_eq!(close_transaction().validate(), Ok(()));
}

#[test]
fn a_close_transaction_with_the_wrong_schema_version_is_refused() {
    let mut transaction = close_transaction();
    transaction.schema_version += 1;
    assert_eq!(transaction.validate(), Err(InvalidCloseTransactionError));
}

#[test]
fn a_close_transaction_with_a_negative_clock_is_refused() {
    let mut transaction = close_transaction();
    transaction.updated_at_ms = -1;
    assert_eq!(transaction.validate(), Err(InvalidCloseTransactionError));
}

#[test]
fn a_close_transaction_whose_authority_event_is_the_wrong_kind_is_refused() {
    let mut transaction = close_transaction();
    transaction.authority_event.kind = HostEvent::Lifecycle;
    assert_eq!(transaction.validate(), Err(InvalidCloseTransactionError));
}

#[test]
fn a_close_transaction_with_a_matching_lifecycle_event_validates() {
    let mut transaction = close_transaction();
    transaction.lifecycle_event = Some(DurableEvent {
        kind: HostEvent::Lifecycle,
        lifecycle: Lifecycle::Closed,
        ..event(2)
    });
    assert_eq!(transaction.validate(), Ok(()));
}

#[test]
fn a_close_transaction_whose_lifecycle_event_is_not_closed_is_refused() {
    let mut transaction = close_transaction();
    transaction.lifecycle_event = Some(DurableEvent {
        kind: HostEvent::Lifecycle,
        lifecycle: Lifecycle::Running,
        ..event(2)
    });
    assert_eq!(transaction.validate(), Err(InvalidCloseTransactionError));
}

#[test]
fn a_close_transaction_whose_lifecycle_event_is_not_numbered_after_the_authority_event_is_refused() {
    let mut transaction = close_transaction();
    transaction.lifecycle_event = Some(DurableEvent {
        kind: HostEvent::Lifecycle,
        lifecycle: Lifecycle::Closed,
        ..event(1)
    });
    assert_eq!(transaction.validate(), Err(InvalidCloseTransactionError));
}

#[test]
fn an_authority_wire_writes_down_with_every_field() {
    let grant = AuthorityGrant::new(
        crate::authority::Principal {
            profile_user: crate::text::AuthorityText::new("alice").expect("plain text within bound"),
            durable_session_id: SessionId::new("r-session").expect("a session id"),
            workspace_root: crate::text::AuthorityText::new("/workspace").expect("plain text within bound"),
            cwd: crate::text::AuthorityText::new("/workspace").expect("plain text within bound"),
            transport_role: crate::authority::TransportRole::Interactive,
            backend: crate::shell::Backend::Native,
            lifetime: crate::authority::TerminalLifetime::Session,
        },
        ActorRole::Human,
        crate::authority::AllowedControls::READ,
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("a grant that allows reading");
    let wire = AuthorityWire {
        schema_version: AUTHORITY_SCHEMA_VERSION,
        session_id: SessionId::new("r-session").expect("a session id"),
        grant,
        verifier: CheckpointChecksum::of(b"authority"),
        revoked: false,
    };
    let written = serde_json::to_value(&wire).expect("an authority wire writes down");
    assert_eq!(written["schema_version"], serde_json::json!(3));
    assert_eq!(written["session_id"], serde_json::json!("r-session"));
    assert_eq!(written["revoked"], serde_json::json!(false));
}

#[test]
fn an_owner_catalog_authority_wire_writes_down_with_every_field() {
    let principal = OwnerCatalogPrincipal {
        profile_user: crate::text::AuthorityText::new("alice").expect("plain text within bound"),
        durable_session_id: SessionId::new("r-session").expect("a session id"),
        workspace_root: crate::text::AbsolutePath::new("/workspace").expect("an absolute path"),
        transport_role: crate::authority::TransportRole::Interactive,
    };
    let wire = OwnerCatalogAuthorityWire {
        schema_version: OWNER_CATALOG_AUTHORITY_SCHEMA_VERSION,
        principal,
        actor: ActorRole::Agent,
        verifier: CheckpointChecksum::of(b"owner"),
    };
    let written = serde_json::to_value(&wire).expect("an owner catalog wire writes down");
    assert_eq!(written["schema_version"], serde_json::json!(2));
    assert_eq!(written["actor"], serde_json::json!("agent"));
    assert_eq!(
        written["principal"]["durable_session_id"],
        serde_json::json!("r-session")
    );
}
