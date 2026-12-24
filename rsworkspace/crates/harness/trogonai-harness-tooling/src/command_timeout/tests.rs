use super::*;

#[test]
fn a_request_without_an_ambient_bound_starts_now() {
    let bound = effective_command_timeout(30_000, None, None, 1_000).expect("the request fits in usize");

    assert_eq!(bound.timeout_ms, 30_000);
    assert_eq!(bound.started_ms, 1_000);
}

#[test]
fn ambient_elapsed_time_shrinks_the_remaining_room() {
    let bound = effective_command_timeout(30_000, Some(20_000), Some(1_000), 6_000).expect("the request fits in usize");

    assert_eq!(bound.timeout_ms, 15_000);
    assert_eq!(bound.started_ms, 6_000);
}
