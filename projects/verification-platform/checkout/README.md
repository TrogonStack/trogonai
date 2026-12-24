# Checkout verification

This fixture keeps the checkout `Decider` unchanged and verifies its event codec,
provider callback policy, JetStream store and SQLite projection together.

`reference-contract.md` defines the owner-approved provider messages, stable
effect keys and rebuildable PostgreSQL projection used by the live qualification
fixtures. It is a reference contract, not a vendor-specific integration.

## Repository proof

Run the complete local proof from the TrogonAI repository root.

```sh
SDKROOT=$(xcrun --show-sdk-path) mise run --skip-tools check:verification-checkout
```

The task first runs `cargo check --locked --no-default-features` for the fixture
and requires Cargo to resolve the checked-in `trogon-decider` crate. It then
compiles the fixture against that source, executes the Rust scenario and
mutation controls, checks the Lean laws, and runs the TLA+ configurations. The
transport case verifies encoded event envelopes before applying the SQLite
projection. It leaves release authorization withheld when Atlas approval or
domain decisions are missing.

## External JetStream qualification

Use a fresh disposable JetStream account. Keep credentials outside the
repository. A local server can be started for a repeatable qualification run.

```sh
mise exec github:nats-io/nats-server@2.14.10 -- \
  nats-server -js -p 4223 -sd /tmp/checkout-live-nats

CHECKOUT_NATS_URL=nats://127.0.0.1:4223 \
CHECKOUT_POSTGRES_URL=postgres://postgres@127.0.0.1:5432/postgres \
  mise exec -- cargo test --locked \
    --manifest-path projects/verification-platform/checkout/rust/Cargo.toml \
    --features provider,transport,reference-provider,postgres --test transport -- \
    --nocapture --test-threads=1
```

Setting `CHECKOUT_NATS_URL` switches the transport test from the embedded
`JetStreamTestServer` to the supplied server. The test creates the `CHECKOUT`
stream and `CHECKOUT_SNAPSHOTS` bucket, exercises the optimistic-concurrency
race, redelivery after a lost acknowledgement, and rebuilds a file-backed
SQLite projection after closing and reopening the database.

The external run qualifies the local JetStream, reference provider and
PostgreSQL projection path. It does not qualify a third-party provider or a
production cluster. The original Decider remains unchanged and the reference
provider is an adapter test fixture with the contract recorded above.
