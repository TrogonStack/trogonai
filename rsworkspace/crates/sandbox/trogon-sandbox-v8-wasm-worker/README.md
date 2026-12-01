# trogon-sandbox-v8-wasm-worker

A sandbox provider worker that runs untrusted JavaScript in a V8 isolate or WebAssembly components in Wasmtime, in
process and without hardware virtualization.

## What it does

- Serves lease dispatches for the `v8_wasm` provider over NATS: runs the guest named by the lease, reports its
  lifecycle on JetStream, and replies with the grant stamped with the worker id.
- Runs a JS guest (`index.js`) or a Wasm guest (`module.wasm`) from a read-only host mount, with CPU time and memory
  limits and no ambient authority.
- Optionally keeps a JS runtime alive per lease (`V8_WASM_PERSISTENT_RUNTIME`), so later `run_command` calls with
  `["eval", "<source>"]` share its globals until the lease is released.
- Answers every other routed verb of a held lease with its typed "not supported" reply instead of timing out.
- Publishes heartbeats with its capacity and execution profile.

## Main items

| Item | Role |
| --- | --- |
| `V8WasmProvider` | The `Provider` implementation: allocates, runs and cancels leases. |
| `run_worker` | Subscribes to dispatch, cancel and routed verb subjects and serves them until cancelled. |
| `serve` | Connects to NATS, starts heartbeats and calls `run_worker`. |
| `WorkerArgs` | Command line and environment configuration of the binary. |
| `run_js`, `run_wasm`, `JsSession` | The guest runtimes, usable on their own. |
| `RoutedVerb` | The per-lease verbs the worker answers. |

## Running

```sh
SANDBOX_NATS_URL=nats://127.0.0.1:4222 cargo run -p trogon-sandbox-v8-wasm-worker
```

| Variable | Default | Meaning |
| --- | --- | --- |
| `SANDBOX_NATS_URL` | `nats://127.0.0.1:4222` | NATS server to serve from. |
| `SANDBOX_MAX_CONCURRENT_LEASES` | `8` | Capacity advertised in heartbeats. |
| `SANDBOX_DISPATCH_FENCE_FILE` | unset | Journal that keeps the dispatch fence across restarts. |

## Tests

```sh
cargo test -p trogon-sandbox-v8-wasm-worker
```

The NATS tests start an ephemeral JetStream server through `trogon-nats` with the `test-support` feature.

## Try a host-side output policy

The `output_audience` example runs a Wasm report guest with a read-only input directory and an empty egress grant.
The producer gives each output a fresh artifact ID and stores its bytes, SHA-256 digest and host-assigned audience
in a local SQLite database. The Finance and public reports both produce `Total: 42`. Each retains its own audience
even though their bytes and digests match.

A delivery process accepts only artifact IDs as work items, commits them to the queue and exits. Before restarting
it, the example clears the audience on a third artifact to simulate missing metadata. The fresh process reads the
queue, verifies the digest of each labeled artifact and checks the recipient before delivery. Both fake destinations
record accepted writes in SQLite. Denials and queue completion commit in the same transaction as the writes.
The example asserts that the Finance report reaches only the ticket, the public report reaches both destinations,
and the unlabeled artifact produces two inspectable denials and zero writes.

From `rsworkspace/`, run:

```sh
rustup target add wasm32-wasip2
mkdir -p target
rustc --edition 2024 --target wasm32-wasip2 -C opt-level=s -C strip=symbols \
  crates/sandbox/trogon-sandbox-v8-wasm-worker/examples/output_audience/guest.rs -o target/audience-guest.wasm
cargo run --locked -p trogon-sandbox-v8-wasm-worker --example output_audience -- target/audience-guest.wasm
```

By default the database is temporary. Append `--database target/handoff.sqlite` to the last command to keep
a new database. Inspect it with `sqlite3 target/handoff.sqlite`:

```sql
SELECT id, audience, hex(digest) FROM artifacts;
SELECT id, destination, body FROM writes ORDER BY id, destination;
SELECT id, destination, reason FROM denials ORDER BY id, destination;
```

### Cross-host experiments

The cross-host delivery, artifact pull and range experiments drive this example from a Python harness in
[`experiments/output-audience`](../../../../experiments/output-audience/README.md).
