use std::{
    convert::Infallible,
    future::{pending, ready},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use async_nats::jetstream;
use trogon_nats::{LeaseRenewInterval, LeaseTtl, NatsKvLeaseConfig, test_support::JetStreamTestServer};

use super::{LeadershipError, run_as_leader};

const IO_TIMEOUT: Duration = Duration::from_secs(1);

fn config() -> NatsKvLeaseConfig {
    NatsKvLeaseConfig::new(
        "LEADERSHIP",
        "active",
        LeaseTtl::from_secs(5).unwrap(),
        LeaseRenewInterval::from_secs(1).unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn a_second_owner_stands_by_until_the_first_is_done() {
    let server = JetStreamTestServer::start().await;
    let js: jetstream::Context = server.jetstream().await;
    let config = config();
    let second_ran = AtomicBool::new(false);
    let second = || {
        run_as_leader(&js, &config, IO_TIMEOUT, async {
            second_ran.store(true, Ordering::Relaxed);
            Ok::<_, Infallible>(())
        })
    };
    let first = run_as_leader(&js, &config, IO_TIMEOUT, async {
        // Longer than the lease lives, so the first owner has to renew it to keep the second out.
        tokio::time::sleep(config.ttl() + Duration::from_secs(1)).await;
        Ok::<_, Infallible>(second().await.unwrap())
    });
    assert_eq!(first.await.unwrap(), Some(None));
    assert!(!second_ran.load(Ordering::Relaxed));
    assert_eq!(second().await.unwrap(), Some(()));
}

#[tokio::test]
async fn a_failed_service_gives_the_lease_back() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let config = config();
    let failed = run_as_leader(&js, &config, IO_TIMEOUT, ready(Err::<(), _>("broken"))).await;
    assert!(matches!(failed, Err(LeadershipError::Service("broken"))));
    let next = run_as_leader(&js, &config, IO_TIMEOUT, ready(Ok::<_, Infallible>(1))).await;
    assert_eq!(next.unwrap(), Some(1));
}

#[tokio::test]
async fn an_owner_that_loses_the_lease_stops() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let config = config();
    let owner = run_as_leader(&js, &config, IO_TIMEOUT, pending::<Result<(), Infallible>>());
    let steal = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let bucket = js.get_key_value("LEADERSHIP").await.unwrap();
        bucket.put("active", "someone else".into()).await.unwrap();
    };
    let (owner, ()) = tokio::join!(owner, steal);
    assert!(matches!(owner, Err(LeadershipError::Lease(_) | LeadershipError::Lost)));
}
