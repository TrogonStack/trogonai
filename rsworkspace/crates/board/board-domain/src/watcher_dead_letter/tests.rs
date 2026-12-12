use trogon_decider::testing::TestCase;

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
