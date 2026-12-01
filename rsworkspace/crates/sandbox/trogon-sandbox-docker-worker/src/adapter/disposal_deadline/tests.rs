use super::*;

#[tokio::test(start_paused = true)]
async fn a_wait_outside_a_targeted_cleanup_keeps_the_per_wait_timeout() {
    assert_eq!(removal_wait_limit(), CONTAINER_DISPOSAL_TIMEOUT);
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
