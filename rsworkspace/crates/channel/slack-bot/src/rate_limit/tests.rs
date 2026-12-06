use super::*;

#[test]
fn new_sets_correct_interval() {
    let limiter = RateLimiter::new(2.0);
    let expected = Duration::from_millis(500);
    assert_eq!(limiter.min_interval, expected);
}

#[tokio::test]
async fn acquire_does_not_block_on_first_call() {
    let limiter = RateLimiter::new(1.0);
    let start = tokio::time::Instant::now();
    limiter.acquire().await;
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(100),
        "First acquire took too long: {elapsed:?}"
    );
}

#[tokio::test]
async fn acquire_throttles_second_call() {
    // Use a very short interval (50ms = 20 rps) so the test is fast.
    let limiter = RateLimiter::new(20.0);
    let start = tokio::time::Instant::now();
    limiter.acquire().await; // first: instant
    limiter.acquire().await; // second: should wait ~50ms
    let elapsed = start.elapsed();
    let min_interval = Duration::from_millis(50);
    assert!(
        elapsed >= min_interval,
        "Two back-to-back acquires should take at least {min_interval:?}, but took {elapsed:?}"
    );
}
