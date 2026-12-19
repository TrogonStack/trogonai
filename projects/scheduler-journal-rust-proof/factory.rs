#[cfg(kani)]
mod journal_factory_proof {
    use super::*;
    use std::num::NonZeroU64;

    fn command() -> CommandId {
        CommandId::new(uuid::Uuid::from_u128(kani::any()))
    }

    fn schedule() -> ScheduleId {
        ScheduleId::from(uuid::Uuid::from_u128(kani::any()))
    }

    fn exact_guard() -> StreamWritePrecondition {
        if kani::any::<bool>() {
            let position: u64 = kani::any();
            kani::assume(position != 0);
            StreamWritePrecondition::At(StreamPosition::new(NonZeroU64::new(position).unwrap()))
        } else {
            StreamWritePrecondition::NoStream
        }
    }

    fn event(command: CommandId, index: usize) -> Event {
        Event {
            id: command.event_id(index),
            r#type: String::from("event"),
            content: vec![kani::any::<u8>()],
            headers: Headers::empty(),
        }
    }

    fn events(command: CommandId) -> Vec<Event> {
        let mut events = vec![event(command, 0)];
        if kani::any::<bool>() {
            events.push(event(command, 1));
        }
        events
    }

    #[kani::proof]
    fn empty_batch_is_rejected() {
        let command = command();
        let schedule = schedule();
        let request = AppendStreamRequest {
            stream_id: &schedule,
            stream_write_precondition: exact_guard(),
            events: vec![],
        };
        let result = PreparedWakeup::from_request(command, &request);
        kani::cover!(true, "empty batch reaches actual factory");
        assert!(result.is_err(), "factory rejects empty batches");
        std::mem::forget(result);
        std::mem::forget(request);
    }

    #[kani::proof]
    fn nonexact_guard_is_rejected() {
        let command = command();
        let schedule = schedule();
        let any = kani::any::<bool>();
        let request = AppendStreamRequest {
            stream_id: &schedule,
            stream_write_precondition: if any {
                StreamWritePrecondition::Any
            } else {
                StreamWritePrecondition::StreamExists
            },
            events: events(command),
        };
        let result = PreparedWakeup::from_request(command, &request);
        kani::cover!(any, "Any guard reaches actual factory");
        kani::cover!(!any, "StreamExists guard reaches actual factory");
        assert!(result.is_err(), "factory rejects nonexact guards");
        std::mem::forget(result);
        std::mem::forget(request);
    }

    #[kani::proof]
    fn mismatched_event_id_is_rejected() {
        let command = command();
        let schedule = schedule();
        let mut events = events(command);
        let index = if events.len() == 2 && kani::any::<bool>() {
            1
        } else {
            0
        };
        let wrong: u128 = kani::any();
        kani::assume(wrong != events[index].id.as_uuid().as_u128());
        events[index].id = EventId::new(uuid::Uuid::from_u128(wrong));
        let request = AppendStreamRequest {
            stream_id: &schedule,
            stream_write_precondition: exact_guard(),
            events,
        };
        let result = PreparedWakeup::from_request(command, &request);
        kani::cover!(index == 0, "first event mismatch reaches actual factory");
        kani::cover!(index == 1, "second event mismatch reaches actual factory");
        assert!(
            result.is_err(),
            "factory rejects mismatched event identities"
        );
        std::mem::forget(result);
        std::mem::forget(request);
    }

    #[kani::proof]
    fn empty_event_type_is_rejected() {
        let command = command();
        let schedule = schedule();
        let mut events = events(command);
        let index = if events.len() == 2 && kani::any::<bool>() {
            1
        } else {
            0
        };
        events[index].r#type = String::new();
        let request = AppendStreamRequest {
            stream_id: &schedule,
            stream_write_precondition: exact_guard(),
            events,
        };
        let result = PreparedWakeup::from_request(command, &request);
        kani::cover!(index == 0, "first empty type reaches actual factory");
        kani::cover!(index == 1, "second empty type reaches actual factory");
        assert!(result.is_err(), "factory rejects empty event types");
        std::mem::forget(result);
        std::mem::forget(request);
    }

    macro_rules! preservation_case {
        ($name:ident, $cover:literal, [$($event_index:literal),+]) => {
            #[kani::proof]
            fn $name() {
                let command = command();
                let schedule = schedule();
                let guard = exact_guard();
                let request = AppendStreamRequest {
                    stream_id: &schedule,
                    stream_write_precondition: guard,
                    events: vec![$(event(command, $event_index)),+],
                };
                let command_value = command.as_uuid().as_u128();
                let schedule_value = schedule.as_uuid().as_u128();
                let event_count = request.events.len();
                let mut event_ids = [0u128; 2];
                let mut payloads = [0u8; 2];
                for index in 0..2 {
                    if index >= event_count {
                        break;
                    }
                    event_ids[index] = request.events[index].id.as_uuid().as_u128();
                    payloads[index] = request.events[index].content[0];
                }
                let result = PreparedWakeup::from_request(command, &request);
                kani::cover!(result.is_ok(), $cover);
                if let Ok(prepared) = &result {
                    assert_eq!(
                        prepared.command_id.as_uuid().as_u128(),
                        command_value,
                        "factory preserves command identity"
                    );
                    assert_eq!(
                        prepared.schedule_id.as_uuid().as_u128(),
                        schedule_value,
                        "factory preserves schedule identity"
                    );
                    assert!(prepared.guard == guard, "factory preserves exact guard");
                    assert_eq!(
                        prepared.events.len(),
                        event_count,
                        "factory preserves event count"
                    );
                    for index in 0..2 {
                        if index >= event_count {
                            break;
                        }
                        assert_eq!(
                            prepared.events[index].id.as_uuid().as_u128(),
                            event_ids[index],
                            "factory preserves event identity"
                        );
                        assert_eq!(
                            prepared.events[index].r#type.as_bytes(),
                            b"event",
                            "factory preserves event type"
                        );
                        assert_eq!(
                            prepared.events[index].content.len(),
                            1,
                            "factory preserves payload length"
                        );
                        assert_eq!(
                            prepared.events[index].content[0], payloads[index],
                            "factory preserves payload byte"
                        );
                        assert!(
                            prepared.events[index].headers.is_empty(),
                            "factory preserves empty headers"
                        );
                    }
                }
                std::mem::forget(result);
                std::mem::forget(request);
            }
        };
    }

    preservation_case!(
        one_event_request_is_preserved,
        "one event reaches actual factory",
        [0]
    );
    preservation_case!(
        two_event_request_is_preserved,
        "two events reach actual factory",
        [0, 1]
    );

    fn classified_event(command: CommandId, index: usize) -> (Event, bool) {
        let expected = command.event_id(index);
        let bad_id: bool = kani::any();
        let empty_type: bool = kani::any();
        let id = if bad_id {
            let wrong: u128 = kani::any();
            kani::assume(wrong != expected.as_uuid().as_u128());
            EventId::new(uuid::Uuid::from_u128(wrong))
        } else {
            expected
        };
        (
            Event {
                id,
                r#type: if empty_type {
                    String::new()
                } else {
                    String::from("event")
                },
                content: vec![kani::any::<u8>()],
                headers: Headers::empty(),
            },
            bad_id || empty_type,
        )
    }

    fn classified_request(count: usize) -> (bool, bool, bool, bool) {
        let command = command();
        let schedule = schedule();
        let guard_tag: u8 = kani::any();
        kani::assume(guard_tag <= 3);
        let guard = match guard_tag {
            0 => StreamWritePrecondition::Any,
            1 => StreamWritePrecondition::StreamExists,
            2 => StreamWritePrecondition::NoStream,
            _ => {
                let raw: u64 = kani::any();
                kani::assume(raw != 0);
                StreamWritePrecondition::At(StreamPosition::new(NonZeroU64::new(raw).unwrap()))
            }
        };
        let (events, bad_event) = match count {
            0 => (vec![], false),
            1 => {
                let (event, bad) = classified_event(command, 0);
                (vec![event], bad)
            }
            2 => {
                let (first, bad_first) = classified_event(command, 0);
                let (second, bad_second) = classified_event(command, 1);
                (vec![first, second], bad_first || bad_second)
            }
            _ => unreachable!("only the declared fixed-count classifiers call this helper"),
        };
        let valid = count != 0 && guard_tag >= 2 && !bad_event;
        let request = AppendStreamRequest {
            stream_id: &schedule,
            stream_write_precondition: guard,
            events,
        };
        let result = PreparedWakeup::from_request(command, &request);
        let accepted = result.is_ok();
        std::mem::forget(result);
        std::mem::forget(request);
        (accepted, valid, guard_tag < 2, bad_event)
    }

    #[kani::proof]
    fn zero_event_requests_are_classified() {
        let (accepted, valid, nonexact, _) = classified_request(0);
        kani::cover!(nonexact, "empty batch and nonexact guard occur together");
        kani::cover!(!nonexact, "empty batch and exact guard occur together");
        assert_eq!(accepted, valid, "factory classifies zero-event requests");
    }

    #[kani::proof]
    fn one_event_requests_are_classified() {
        let (accepted, valid, nonexact, bad_event) = classified_request(1);
        kani::cover!(
            valid && accepted,
            "classified valid one-event request reaches acceptance"
        );
        kani::cover!(
            nonexact && bad_event,
            "nonexact guard and bad one-event input occur together"
        );
        assert_eq!(accepted, valid, "factory classifies one-event requests");
    }

    #[kani::proof]
    fn two_event_requests_are_classified() {
        let (accepted, valid, nonexact, bad_event) = classified_request(2);
        kani::cover!(
            valid && accepted,
            "classified valid two-event request reaches acceptance"
        );
        kani::cover!(
            nonexact && bad_event,
            "nonexact guard and bad two-event input occur together"
        );
        assert_eq!(accepted, valid, "factory classifies two-event requests");
    }
}
