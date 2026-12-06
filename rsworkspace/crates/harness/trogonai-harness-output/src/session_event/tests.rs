use super::*;

fn journal() -> EventJournal {
    EventJournal::new(SessionId::new("r-session").unwrap())
}

#[test]
fn reconnect_replays_only_the_unread_suffix_across_turns() {
    let mut journal = journal();
    for turn in [1, 1, 2, 2] {
        journal
            .append(
                TurnId::new(turn),
                SessionEvent::TextChunk {
                    origin: TextOrigin::Assistant,
                    text: "line\nwith secret".into(),
                },
            )
            .unwrap();
    }
    let first = &journal.events_after(None).unwrap()[..2];
    let rest = journal.events_after(first.last().map(|event| event.seq)).unwrap();
    assert_eq!(
        first
            .iter()
            .chain(rest)
            .map(|event| event.seq.get())
            .collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    assert!(journal.events_after(Some(EventSequence::new(4))).unwrap().is_empty());
    assert_eq!(
        journal.events_after(Some(EventSequence::new(5))),
        Err(JournalError::FutureCursor)
    );
    let jsonl = journal.to_jsonl().unwrap();
    assert_eq!(jsonl.lines().count(), 4);
    assert_eq!(
        EventJournal::from_jsonl(journal.session_id.clone(), &jsonl)
            .unwrap()
            .events,
        journal.events
    );
}

#[test]
fn replay_rejects_duplicate_gap_wrong_session_and_unknown_version() {
    let mut journal = journal();
    journal
        .append(
            TurnId::new(1),
            SessionEvent::ReasoningChunk {
                text: "consider".into(),
            },
        )
        .unwrap();
    let original = journal.to_jsonl().unwrap();
    for bad in [
        original.repeat(2),
        original.replace("\"seq\":1", "\"seq\":2"),
        original.replace("r-session", "s-session"),
        original.replace("\"protocol_version\":1", "\"protocol_version\":2"),
    ] {
        assert!(matches!(
            EventJournal::from_jsonl(journal.session_id.clone(), &bad),
            Err(JournalError::InvalidEnvelope)
        ));
    }
}
