#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "test assertions may fail loudly"
)]

use super::*;
use std::time::Duration;

#[tokio::test]
async fn a_timed_out_wait_can_resume_and_completion_is_cached() {
    let (sender, receiver) = oneshot::channel();
    let mut output = TerminalSubscription::new(receiver);
    assert!(
        tokio::time::timeout(Duration::from_millis(1), output.wait_for_exit())
            .await
            .is_err()
    );
    assert!(sender.send(()).is_ok());
    assert_eq!(output.wait_for_exit().await, Ok(()));
    assert_eq!(output.wait_for_exit().await, Ok(()));
}

#[tokio::test]
async fn a_stopped_forwarder_is_cached_without_repolling_the_receiver() {
    let (sender, receiver) = oneshot::channel();
    let mut output = TerminalSubscription::new(receiver);
    drop(sender);
    assert_eq!(output.wait_for_exit().await, Err(TerminalDrainError::ForwarderStopped));
    assert_eq!(output.wait_for_exit().await, Err(TerminalDrainError::ForwarderStopped));
}
