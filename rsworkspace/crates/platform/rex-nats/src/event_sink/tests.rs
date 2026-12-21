use trogonai_proto::rex::v1::SessionCreated;

use super::*;
use crate::subjects::{BlockKey, EventKind, EventTarget, HostAlias, SessionKey};

fn block_subject(event: EventKind) -> EventSubject {
    EventSubject::new(
        HostAlias::new("host-a").expect("host"),
        EventTarget::Block {
            session: SessionKey::new("8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01").expect("session"),
            block: BlockKey::new("018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3").expect("block"),
        },
        event,
    )
    .expect("event subject")
}

#[test]
fn envelope_event_type_must_match_the_subject() {
    let subject = block_subject(EventKind::BlockCwdChanged);
    let envelope = EventEnvelope {
        event_id: Some("evt-1".to_owned()),
        event_type: Some("block.renamed".to_owned()),
        ..EventEnvelope::default()
    };
    assert!(matches!(
        NormalizedEvent::new(subject, envelope),
        Err(EventSinkError::EventTypeMismatch { .. })
    ));
}

#[test]
fn envelope_requires_an_event_id() {
    let subject = block_subject(EventKind::BlockCwdChanged);
    let envelope = EventEnvelope {
        event_type: Some("cwd_changed".to_owned()),
        ..EventEnvelope::default()
    };
    assert_eq!(
        NormalizedEvent::new(subject, envelope),
        Err(EventSinkError::MissingEventId)
    );
}

#[test]
fn rex_contract_event_rejects_missing_data_and_wrong_targets_with_shared_terminals() {
    for data in [None, Some(SessionCreated::default().into())] {
        let envelope = EventEnvelope {
            event_id: Some("evt-1".to_owned()),
            event_type: Some("created".to_owned()),
            data,
            ..EventEnvelope::default()
        };

        assert!(NormalizedEvent::new(block_subject(EventKind::BlockCreated), envelope).is_err());
    }
}
