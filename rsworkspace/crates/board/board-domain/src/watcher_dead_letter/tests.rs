use trogon_decider::testing::TestCase;
use trogon_decider_runtime::{EventData, EventDecode, EventEncode, EventType};

use super::*;

fn dead_letter(cursor: &str) -> DeadLetter {
    DeadLetter {
        delivery_id: format!("brd.hook.7.{cursor}"),
        board: "brd".to_owned(),
        watcher: "hook".to_owned(),
        cursor: cursor.to_owned(),
        attempts: 2,
    }
}

fn command(cursor: &str) -> DeadLetterDelivery {
    DeadLetterDelivery {
        subject: "trogonai.board.v1.watchers.dlq.hook".to_owned(),
        dead_letter: dead_letter(cursor),
    }
}

#[test]
fn each_delivery_is_dead_lettered_once() {
    TestCase::<DeadLetterDelivery>::new()
        .given_no_history()
        .when(command("c1"))
        .then([proto::dead_lettered(&dead_letter("c1"))]);
    TestCase::<DeadLetterDelivery>::new()
        .given([proto::dead_lettered(&dead_letter("c1"))])
        .when(command("c1"))
        .then_error(DeadLetterDecideError::AlreadyDeadLettered);
    TestCase::<DeadLetterDelivery>::new()
        .given([proto::dead_lettered(&dead_letter("c1"))])
        .when(command("c2"))
        .then([proto::dead_lettered(&dead_letter("c2"))]);
}

#[test]
fn legacy_records_keep_the_delivery_id_they_were_published_with() {
    let record = br#"{"board":"brd","watcher":"hook","cursor":"c1","attempts":2}"#;
    let event = LegacyDeadLetter::decode(record)
        .unwrap()
        .into_event(Some("brd.hook.7.c1"));
    assert_eq!(event, proto::dead_lettered(&dead_letter("c1")));
    TestCase::<DeadLetterDelivery>::new()
        .given([event.clone()])
        .when(command("c1"))
        .then_error(DeadLetterDecideError::AlreadyDeadLettered);
    let decoded = v1::DeadLetterEvent::decode(EventData::new(event.event_type().unwrap(), &event.encode().unwrap()))
        .unwrap()
        .into_decoded()
        .unwrap();
    assert_eq!(decoded, event);
}
