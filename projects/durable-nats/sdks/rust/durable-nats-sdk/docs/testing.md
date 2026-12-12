# Testing

## Unit tests with `Client::local()`

`Client::local()` returns a `Client` instance backed by `LocalNetwork`, an in-process state machine that mirrors the server's promise/task protocol. No NATS connection or Docker container is required.

```rust
use durable_nats_sdk::client::Client;
use durable_nats_sdk::codec;
use durable_nats_sdk::promises::CreateOptions;

#[tokio::test]
async fn test_resolve_and_await() {
    let client = Client::local();

    let (_, handle) = client
        .promises()
        .create(CreateOptions::new("test-1", i64::MAX))
        .await
        .unwrap();

    client
        .promises()
        .resolve("test-1", codec::encode(&42i64).unwrap())
        .await
        .unwrap();

    let result = handle.await_result().await.unwrap();
    let n: i64 = codec::decode(&result).unwrap().unwrap();
    assert_eq!(n, 42);
}
```

### Pattern: register, step, assert

To test a registered function directly, start a workflow and resolve it, then assert on the handle:

```rust
#[tokio::test]
async fn test_function_output() {
    let client = Client::local();

    let handle = client
        .workflows()
        .start("add-test-1", "add", &serde_json::json!([3, 4]))
        .await
        .unwrap();

    // Simulate the worker settling the promise with the expected result.
    client
        .promises()
        .resolve("add-test-1", codec::encode(&7i64).unwrap())
        .await
        .unwrap();

    let result = handle.await_result().await.unwrap();
    let n: i64 = codec::decode(&result).unwrap().unwrap();
    assert_eq!(n, 7);
}
```

## Push fast path with `LocalNetwork`

`LocalNetwork` delivers push messages through in-process `mpsc` channels. `Handle::await_result` exercises the fast path automatically:

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_push_listener() {
    let client = Client::local();
    let promises = client.promises();

    let (_, handle) = promises
        .create(CreateOptions::new("push-test", i64::MAX))
        .await
        .unwrap();

    let p2 = promises.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        p2.resolve("push-test", codec::encode(&"done!").unwrap())
            .await
            .unwrap();
    });

    let result = handle.await_result().await.unwrap();
    let s: String = codec::decode(&result).unwrap().unwrap();
    assert_eq!(s, "done!");
}
```

## Schedule tests with `MockClock`

The production `LocalNetwork` uses the real system clock for cron tasks. For deterministic schedule tests, inject a `MockClock`:

```rust
use std::sync::Arc;
use durable_nats_sdk::local_network::{LocalNetwork, MockClock};
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::PromiseClient;
use durable_nats_sdk::schedules::{ScheduleClient, ScheduleCreateOptions};

#[tokio::test]
async fn test_cron_tick_fires_with_mock_clock() {
    // Start the clock at 2025-01-01 00:00:30 UTC (30 s into the minute).
    let start_ms: i64 = 1_735_689_630_000;
    let (clock, handle) = MockClock::new(start_ms);

    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let transport = Arc::new(Transport::new(network, "test"));

    let schedules = ScheduleClient::new(transport.clone());
    let promises = PromiseClient::new(transport.clone());

    schedules
        .create(ScheduleCreateOptions::new(
            "test-sched",
            "* * * * *",        // every minute
            "tick-promise-{ts}",
            i64::MAX,
        ))
        .await
        .unwrap();

    // Yield so the spawned cron task reaches its sleep point before we advance.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }

    // Advance the clock to just past the next minute boundary (00:01:00 UTC).
    let next_minute_ms: i64 = 1_735_689_660_000;
    handle.advance_to_ms(next_minute_ms + 1);

    // Wait for the cron task to create the promise.
    let expected_id = format!("tick-promise-{}", next_minute_ms + 1);
    let deadline = std::time::Duration::from_secs(5);
    let start = std::time::Instant::now();
    loop {
        if promises.get(&expected_id).await.is_ok() {
            break;
        }
        assert!(start.elapsed() < deadline, "cron task did not fire");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    let p = promises.get(&expected_id).await.unwrap();
    assert!(p.is_pending());
}
```

### `MockClock` API

| Method | Description |
|--------|-------------|
| `MockClock::new(start_ms) -> (MockClock, MockClockHandle)` | Create a clock starting at `start_ms` Unix milliseconds. |
| `MockClockHandle::advance_to_ms(new_ms)` | Advance the clock and wake all sleeping cron tasks. |
| `MockClockHandle::now_ms()` | Read the current mock time. |

> Note: `MockClock` wakes tasks that are sleeping until a timestamp `<= new_ms`. Advancing to a past time has no effect on already-sleeping tasks. Always advance forward.

## Driving a task with `process_task`

`worker::process_task` runs one delivered task exactly as the worker loop does, so a `LocalNetwork` test can exercise suspension, release, divergence, and in-flight markers without NATS. Create the root promise and task, call `process_task`, then read the promises back through the transport. See `tests/replay_safety_test.rs` for a harness that does this, including a recording `Network` wrapper that proves a replay only issues `promise.get`.

For replaying a stored run against patched code, see [debugging.md](debugging.md).

## Where `LocalNetwork` diverges from the real server

| Behaviour | `LocalNetwork` | Real server |
|-----------|---------------|-------------|
| Cron tick timing | Driven by `Clock` trait (real or mock) | Real UTC wall clock, minute-granularity |
| Task TTL expiry | Applied on the next request after the lease deadline; heartbeats renew matching leases | Real expiry + re-delivery after TTL ms |
| Worker subscription | Not supported (no `workers.*` subscriber) | NATS plain-publish to `workers.<group>` |
| Partition routing | Single in-process state machine | Partitioned JetStream consumers |
| `promise.register_listener` | In-process mpsc channel | NATS publish to the registered inbox |

The most important practical difference is that `LocalNetwork` does not run the worker subscription loop. Tests that need to exercise the full `register` + `start` + execute path require a real NATS server and the `durable-nats` binary (see the `#[ignore]` tests in `tests/`).

## Integration tests requiring Docker

The crate's live integration tests share `tests/support/live_harness.rs`. The
harness owns a real NATS broker and `durable-nats` engine for each run, records
their identities, and cleans them up after normal exits, failures, and SIGKILL.
They are gated with `#[ignore]` and require Docker plus a built engine binary.

Build the engine from the repository root, then run the live suite:

```sh
mise exec -- cargo build --locked --bin durable-nats
DURABLE_NATS_E2E_BINARY=/path/to/durable-nats \
DURABLE_NATS_LIVE_REQUIRED=1 \
mise exec -- cargo test --locked -- --ignored
```

For a single test, add `--test live_search_test`. For an existing broker,
set `DURABLE_NATS_LIVE_NATS_URL` and either
`DURABLE_NATS_LIVE_NATS_ANONYMOUS=1` or `DURABLE_NATS_LIVE_NATS_CREDS`.
Without `DURABLE_NATS_LIVE_REQUIRED=1`, missing prerequisites print a skip
reason and the test returns early.

See [live-tests.md](live-tests.md) for profiles, environment variables,
ownership rules, watchdog behavior, snapshot bounds, and harness tests.
See [resource-bounds.md](resource-bounds.md) for the measured resource
counters, fixture, and live plateau.
