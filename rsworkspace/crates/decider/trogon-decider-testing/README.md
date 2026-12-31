# trogon-decider-testing

Add this crate to the domain crate's development dependencies to test a
[decider](../trogon-decider/README.md) in memory.

```toml
[dev-dependencies]
trogon-decider-testing = { workspace = true }
```

Use `TestCase` to replay a stream, run one command and check the emitted events,
a rejection or an existing terminal outcome.

```rust
use trogon_decider_testing::TestCase;

TestCase::<OpenAccount>::new()
    .given_no_history()
    .when(OpenAccount { account_id: "account-1" })
    .then([AccountEvent::Opened])
    .then_state(AccountState::Open);
```

See the [complete example](src/lib.rs) for the command and state definitions.
Use `assert_round_trips` for event codecs and `evaluate_decision` for tests that
need to inspect the full decision result. For persistence and concurrency
checks, run commands through the [runtime](../trogon-decider-runtime/README.md).
