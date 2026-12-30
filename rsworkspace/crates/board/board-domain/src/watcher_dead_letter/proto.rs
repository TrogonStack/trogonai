//! Conversions between dead letters and their stored protobuf form.

use trogonai_board_coordination_proto::watchers::{DeadLetterEventCase, v1};

use super::values::DeadLetter;

pub(super) fn dead_lettered(value: &DeadLetter) -> v1::DeadLetterEvent {
    v1::DeadLetterEvent {
        event: Some(DeadLetterEventCase::DeliveryDeadLettered(Box::new(
            v1::DeliveryDeadLettered {
                delivery_id: value.delivery_id.clone(),
                board: value.board.clone(),
                watcher: value.watcher.clone(),
                cursor: value.cursor.clone(),
                attempts: value.attempts,
            },
        ))),
    }
}

pub(super) fn dead_letter_from_proto(value: &v1::DeliveryDeadLettered) -> DeadLetter {
    DeadLetter {
        delivery_id: value.delivery_id.clone(),
        board: value.board.clone(),
        watcher: value.watcher.clone(),
        cursor: value.cursor.clone(),
        attempts: value.attempts,
    }
}
