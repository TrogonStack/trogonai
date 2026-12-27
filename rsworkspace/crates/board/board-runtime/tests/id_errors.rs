#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use board_runtime::{board_id, valid_message_id, valid_reply_id, valid_schedule_id, valid_thread_id};

#[test]
fn a_board_id_error_states_the_format_with_a_valid_example() {
    let error = board_id("brd_1767225600").unwrap_err().to_string();
    assert!(error.starts_with("invalid board id"), "{error}");
    assert!(
        error.contains("`brd_` followed by 26 lowercase ULID characters"),
        "{error}"
    );
    assert!(error.contains("brd_01hzx3k5m7n9p1q3r5s7t9v0w2"), "{error}");
}

#[test]
fn the_example_in_the_error_is_itself_a_valid_board_id() {
    board_id("brd_01hzx3k5m7n9p1q3r5s7t9v0w2").unwrap();
    for wrong in [
        "brd-01hzx3k5m7n9p1q3r5s7t9v0w2",
        "brd_01hzx3k5m7n9p1q3r5s7t9v0wi",
        "",
        "brd_",
        "brd_01HZX3K5M7N9P1Q3R5S7T9V0W2",
        "thr_01hzx3k5m7n9p1q3r5s7t9v0w2",
        "brd_81hzx3k5m7n9p1q3r5s7t9v0w2",
    ] {
        assert!(board_id(wrong).is_err(), "{wrong}");
    }
}

#[test]
fn conversation_and_schedule_ids_require_their_own_prefix_and_a_lowercase_ulid() {
    let thread = "thr_01hzx3k5m7n9p1q3r5s7t9v0w2";
    let reply = "msg_01hzx3k5m7n9p1q3r5s7t9v0w2";
    let schedule = "sch_01hzx3k5m7n9p1q3r5s7t9v0w2";
    assert!(valid_thread_id(thread) && !valid_reply_id(thread));
    assert!(valid_reply_id(reply) && !valid_thread_id(reply));
    assert!(valid_message_id(thread) && valid_message_id(reply));
    assert!(valid_schedule_id(schedule) && !valid_message_id(schedule));
    assert!(!valid_message_id("msg_81hzx3k5m7n9p1q3r5s7t9v0w2"));
    assert!(!valid_thread_id("thr_01hzx3k5m7n9p1q3r5s7t9v0wi"));
    assert!(!valid_schedule_id("sch_short"));
    // A Scheduler schedule: same prefix, but a UUID.
    assert!(!valid_schedule_id("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45"));
    assert!(!valid_message_id("msg-01hzx3k5m7n9p1q3r5s7t9v0w2"));
    assert!(!valid_thread_id("thr-01hzx3k5m7n9p1q3r5s7t9v0w2"));
    assert!(!valid_schedule_id("sch-01hzx3k5m7n9p1q3r5s7t9v0w2"));
}
