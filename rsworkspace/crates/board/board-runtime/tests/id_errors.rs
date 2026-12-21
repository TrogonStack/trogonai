#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use board_runtime::board_id;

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
