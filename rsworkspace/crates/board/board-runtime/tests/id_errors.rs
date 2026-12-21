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
    board_id("brd-01hzx3k5m7n9p1q3r5s7t9v0w2").unwrap();
    for wrong in [
        "brd-81hzx3k5m7n9p1q3r5s7t9v0w2",
        "brd_01hzx3k5m7n9p1q3r5s7t9v0wi",
        "",
        "brd_",
        "brd_01HZX3K5M7N9P1Q3R5S7T9V0W2",
        "thr-01hzx3k5m7n9p1q3r5s7t9v0w2",
        "brd_81hzx3k5m7n9p1q3r5s7t9v0w2",
    ] {
        assert!(board_id(wrong).is_err(), "{wrong}");
    }
}

#[test]
fn conversation_and_schedule_ids_keep_their_type_and_ulid_constraints_across_separators() {
    for separator in ['_', '-'] {
        let thread = format!("thr{separator}01hzx3k5m7n9p1q3r5s7t9v0w2");
        let reply = format!("msg{separator}01hzx3k5m7n9p1q3r5s7t9v0w2");
        let schedule = format!("sch{separator}01hzx3k5m7n9p1q3r5s7t9v0w2");
        assert!(valid_thread_id(&thread) && !valid_reply_id(&thread));
        assert!(valid_reply_id(&reply) && !valid_thread_id(&reply));
        assert!(valid_message_id(&thread) && valid_message_id(&reply));
        assert!(valid_schedule_id(&schedule) && !valid_message_id(&schedule));
        assert!(!valid_message_id(&format!("msg{separator}81hzx3k5m7n9p1q3r5s7t9v0w2")));
        assert!(!valid_thread_id(&format!("thr{separator}01hzx3k5m7n9p1q3r5s7t9v0wi")));
        assert!(!valid_schedule_id(&format!("sch{separator}short")));
    }
}
