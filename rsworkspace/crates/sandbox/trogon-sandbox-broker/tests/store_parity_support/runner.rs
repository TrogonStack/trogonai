use std::cell::Cell;
use std::error::Error;
use std::fmt::Debug;

use async_nats::jetstream;
use proptest::strategy::Strategy;
use proptest::test_runner::{Config, TestCaseError, TestRunner};
use trogon_nats::test_support::JetStreamTestServer;

const CASES_PER_NATS_CASE: u32 = 4;

/// Shrinking has no limit by default, and a CI job that times out while shrinking never prints the failure.
const MAX_SHRINK_MILLIS: u32 = 5 * 60 * 1000;

/// Checks `check` on generated inputs, giving every case a bucket name of its own on one NATS server. The bucket is
/// deleted after the case, so a long run does not fill the server.
pub(crate) fn run<S, F>(strategy: S, check: F) -> Result<(), Box<dyn Error>>
where
    S: Strategy,
    S::Value: Clone + Debug,
    F: AsyncFn(jetstream::Context, String, S::Value) -> Result<(), TestCaseError>,
{
    let runtime = tokio::runtime::Runtime::new()?;
    // The NATS client and the container need a runtime when they are built and when they are dropped.
    let _entered = runtime.enter();
    let (_server, jetstream) = runtime.block_on(async {
        let server = JetStreamTestServer::start().await;
        let jetstream = server.jetstream().await;
        (server, jetstream)
    });
    let defaults = Config::default();
    let mut runner = TestRunner::new(Config {
        cases: (defaults.cases / CASES_PER_NATS_CASE).max(1),
        failure_persistence: None,
        max_shrink_time: MAX_SHRINK_MILLIS,
        ..defaults
    });
    let next_bucket = Cell::new(0_u64);
    runner
        .run(&strategy, |input| {
            let bucket = format!("parity-{}", next_bucket.replace(next_bucket.get() + 1));
            runtime.block_on(async {
                let outcome = check(jetstream.clone(), bucket.clone(), input).await;
                let deleted = jetstream.delete_key_value(&bucket).await;
                outcome?;
                deleted?;
                Ok(())
            })
        })
        .map_err(|failure| {
            // Printed, because a test's error is shown escaped on one line.
            eprintln!("{failure}");
            failure.to_string().into()
        })
}
