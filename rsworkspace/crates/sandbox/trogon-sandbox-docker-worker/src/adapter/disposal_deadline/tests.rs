use super::*;

#[tokio::test(start_paused = true)]
async fn a_wait_outside_a_targeted_cleanup_runs_until_the_engine_stops_making_progress() {
    let started = Instant::now();
    assert_eq!(removal_wait_limit(), CONTAINER_DISPOSAL_TIMEOUT);
    assert_eq!(removal_deadline(started, None), started + CONTAINER_DISPOSAL_TIMEOUT);
    let progressed = started + Duration::from_secs(40);
    assert_eq!(
        removal_deadline(started, Some(progressed)),
        progressed + CONTAINER_DISPOSAL_TIMEOUT
    );
}

#[tokio::test(start_paused = true)]
async fn progress_before_a_wait_does_not_shorten_it() {
    let started = Instant::now() + Duration::from_secs(60);
    assert_eq!(
        removal_deadline(started, Some(Instant::now())),
        started + CONTAINER_DISPOSAL_TIMEOUT
    );
}

#[tokio::test(start_paused = true)]
async fn steady_progress_stops_at_the_ceiling() {
    let started = Instant::now();
    let progressed = started + REMOVAL_WAIT_CEILING;
    assert_eq!(
        removal_deadline(started, Some(progressed)),
        started + REMOVAL_WAIT_CEILING
    );
}

#[tokio::test(start_paused = true)]
async fn the_cleanup_budget_bounds_a_wait_however_many_removals_are_queued() {
    let started = Instant::now();
    let deadline =
        within_cleanup_budget(async { removal_deadline(started, Some(started + REMOVAL_WAIT_CEILING)) }).await;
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
