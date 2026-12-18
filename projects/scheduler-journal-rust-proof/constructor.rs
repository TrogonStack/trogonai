
#[cfg(kani)]
mod journal_constructor_proof {
    use super::*;
    use std::num::NonZeroU64;

    fn position() -> StreamPosition {
        let raw: u64 = kani::any();
        kani::assume(raw != 0);
        StreamPosition::new(NonZeroU64::new(raw).unwrap())
    }

    fn preparation(guard: StreamWritePrecondition) -> PreparedWakeup {
        PreparedWakeup {
            command_id: CommandId::new(uuid::Uuid::from_u128(kani::any())),
            schedule_id: ScheduleId::from(uuid::Uuid::from_u128(kani::any())),
            guard,
            events: vec![Event {
                id: EventId::new(uuid::Uuid::from_u128(kani::any())),
                r#type: String::from("event"),
                content: vec![kani::any::<u8>()],
                headers: Headers::empty(),
            }],
        }
    }

    fn guard() -> StreamWritePrecondition {
        if kani::any::<bool>() {
            StreamWritePrecondition::At(position())
        } else {
            StreamWritePrecondition::NoStream
        }
    }

    fn receipt() -> Option<StreamPosition> {
        if kani::any::<bool>() { Some(position()) } else { None }
    }

    #[kani::proof]
    fn zero_revision_is_rejected() {
        let prepared = preparation(guard());
        kani::cover!(true, "zero revision input reaches actual constructor");
        assert!(WakeupJournalEntry::new(prepared, 0, receipt()).is_err());
    }

    #[kani::proof]
    fn receipt_at_or_before_guard_is_rejected() {
        let guard = position();
        let confirmed = position();
        kani::assume(confirmed.as_u64() <= guard.as_u64());
        let prepared = preparation(StreamWritePrecondition::At(guard));
        kani::cover!(true, "receipt at or before guard reaches actual constructor");
        assert!(WakeupJournalEntry::new(prepared, kani::any(), Some(confirmed)).is_err());
    }

    #[kani::proof]
    fn accepted_fields_are_preserved() {
        let revision: u64 = kani::any();
        kani::assume(revision != 0);
        let guard = guard();
        let confirmed = receipt();
        if let (StreamWritePrecondition::At(before), Some(after)) = (guard, confirmed) {
            kani::assume(after.as_u64() > before.as_u64());
        }
        let prepared = preparation(guard);
        let command = prepared.command_id.as_uuid().as_u128();
        let schedule = prepared.schedule_id.as_uuid().as_u128();
        let event_id = prepared.events[0].id.as_uuid().as_u128();
        let payload = prepared.events[0].content[0];
        kani::cover!(true, "accepted scalar preconditions are satisfiable");
        let result = WakeupJournalEntry::new(prepared, revision, confirmed);
        kani::cover!(result.is_ok(), "actual constructor returns accepted nonempty entry");
        assert!(result.is_ok());
        let entry = result.unwrap();
        assert_eq!(entry.revision, revision);
        assert_eq!(entry.confirmed.map(StreamPosition::as_u64), confirmed.map(StreamPosition::as_u64));
        assert_eq!(entry.prepared.command_id.as_uuid().as_u128(), command);
        assert_eq!(entry.prepared.schedule_id.as_uuid().as_u128(), schedule);
        assert_eq!(entry.prepared.events.len(), 1);
        assert_eq!(entry.prepared.events[0].id.as_uuid().as_u128(), event_id);
        assert_eq!(entry.prepared.events[0].r#type.as_bytes(), b"event");
        assert_eq!(entry.prepared.events[0].content.len(), 1);
        assert_eq!(entry.prepared.events[0].content[0], payload);
        assert!(entry.prepared.events[0].headers.is_empty());
        match (entry.prepared.guard, guard) {
            (StreamWritePrecondition::At(actual), StreamWritePrecondition::At(expected)) => {
                assert_eq!(actual.as_u64(), expected.as_u64());
            }
            (StreamWritePrecondition::NoStream, StreamWritePrecondition::NoStream) => {}
            _ => panic!("original guard was not preserved"),
        }
    }
}
