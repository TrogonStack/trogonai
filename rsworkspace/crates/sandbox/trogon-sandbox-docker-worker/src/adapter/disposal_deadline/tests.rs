use super::*;

#[tokio::test(start_paused = true)]
async fn a_wait_outside_a_targeted_cleanup_allows_for_the_removals_alongside_it() {
    let started = Instant::now();
    assert_eq!(removal_wait_limit(), CONTAINER_DISPOSAL_TIMEOUT);
    assert_eq!(removal_deadline(started, 0), started + CONTAINER_DISPOSAL_TIMEOUT);
    assert_eq!(
        removal_deadline(started, 15),
        started + CONTAINER_DISPOSAL_TIMEOUT + QUEUED_REMOVAL_ALLOWANCE * 15
    );
}

#[tokio::test(start_paused = true)]
async fn a_deep_queue_does_not_overflow_the_deadline() {
    let started = Instant::now();
    assert!(removal_deadline(started, usize::MAX) > removal_deadline(started, 15));
}

#[tokio::test(start_paused = true)]
async fn the_cleanup_budget_bounds_a_wait_however_many_removals_are_queued() {
    let started = Instant::now();
    let deadline = within_cleanup_budget(async { removal_deadline(started, 100) }).await;
    assert_eq!(deadline, started + TARGETED_CLEANUP_BUDGET);
}

#[tokio::test(start_paused = true)]
async fn waits_inside_a_targeted_cleanup_share_one_deadline() {
    let (first, second, spent) = within_cleanup_budget(async {
        let first = removal_wait_limit();
        tokio::time::sleep(Duration::from_secs(18)).await;
        let second = removal_wait_limit();
        tokio::time::sleep(Duration::from_secs(10)).await;
        (first, second, removal_wait_limit())
    })
    .await;
    assert_eq!(first, TARGETED_CLEANUP_BUDGET);
    assert_eq!(second, TARGETED_CLEANUP_BUDGET - Duration::from_secs(18));
    assert_eq!(spent, MIN_REMOVAL_WAIT);
}

#[test]
fn the_budget_leaves_room_inside_the_broker_reply_window() {
    let longest = TARGETED_CLEANUP_BUDGET + MIN_REMOVAL_WAIT * 3;
    assert!(longest < trogon_sandbox_protocol::WORKER_CLEANUP_REPLY_TIMEOUT);
    assert!(TARGETED_CLEANUP_BUDGET > CONTAINER_DISPOSAL_TIMEOUT);
}
