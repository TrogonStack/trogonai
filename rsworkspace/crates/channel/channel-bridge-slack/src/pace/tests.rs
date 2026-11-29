use super::{Limit, Pace};
use crate::slack_channel_id::SlackChannelId;
use std::time::Duration;
use tokio::time::Instant;

fn pace() -> Pace {
    Pace::new(Duration::from_millis(1200), Duration::from_secs(1))
}

/// Edits from different conversations share one workspace-wide budget: the
/// second waits for the first's slot to pass, whoever it is for.
#[tokio::test(start_paused = true)]
async fn edits_are_spaced_across_every_conversation() {
    let pace = pace();
    let start = Instant::now();
    pace.admit(Limit::Update).await;
    pace.admit(Limit::Update).await;
    pace.admit(Limit::Update).await;
    assert_eq!(start.elapsed(), Duration::from_millis(2400));
}

/// Posts are limited per channel, so two channels do not wait on each other.
#[tokio::test(start_paused = true)]
async fn posts_are_spaced_per_channel() {
    let pace = pace();
    let a = Limit::Post(SlackChannelId::new("C1").expect("id"));
    let b = Limit::Post(SlackChannelId::new("C2").expect("id"));
    let start = Instant::now();
    pace.admit(a).await;
    pace.admit(b).await;
    assert_eq!(start.elapsed(), Duration::ZERO, "another channel goes at once");
    pace.admit(a).await;
    assert_eq!(
        start.elapsed(),
        Duration::from_secs(1),
        "the same channel waits its turn"
    );
}

/// A 429 stops every call, of every kind, until Slack's wait has passed.
#[tokio::test(start_paused = true)]
async fn a_pause_holds_every_call() {
    let pace = pace();
    pace.pause(Duration::from_secs(5));
    let start = Instant::now();
    pace.admit(Limit::Unpaced).await;
    assert_eq!(start.elapsed(), Duration::from_secs(5));
    pace.admit(Limit::Post(SlackChannelId::new("C1").expect("id"))).await;
    assert_eq!(start.elapsed(), Duration::from_secs(5), "the pause is over");
}

/// Calls already waiting for a slot when a 429 arrives wait out the pause too,
/// and then still go out one slot apart rather than all at once.
#[tokio::test(start_paused = true)]
async fn a_pause_holds_calls_already_waiting_and_keeps_them_spaced() {
    let pace = pace();
    let start = Instant::now();
    pace.admit(Limit::Update).await;
    let queued = |_| async {
        pace.admit(Limit::Update).await;
        start.elapsed()
    };
    let (second, third, ()) = tokio::join!(queued(()), queued(()), async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        pace.pause(Duration::from_secs(5));
    });
    assert_eq!(second, Duration::from_millis(5500), "released when the pause ends");
    assert_eq!(third, Duration::from_millis(6700), "one slot after the second");
}
