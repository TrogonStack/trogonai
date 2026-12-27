# Sandbox testing policy

The rules below keep the sandbox crates under `rsworkspace/crates/sandbox` from drifting.

## Ignored tests

An `#[ignore]` test never runs under `cargo test`, so it can rot silently.

- Give every ignored test a reason: `#[ignore = "requires Linux, bwrap, and curl"]`. A bare `#[ignore]` hides what the test needs.
- An ignored test needs something that runs it, such as a CI job, a live verification run or a documented command. Say which in the reason or in the test's doc comment.
- Tests that need an external service (a NATS server, a Docker daemon, a vendor account) are ignored with a reason naming the requirement, and run only where that requirement exists.

Every ignored test is listed in `rsworkspace/crates/sandbox/ignored-tests.tsv` with its path, test function and reason. The file is generated, so do not edit it by hand. A new ignored test needs a reason. The count of bare `#[ignore]` attributes is capped (`MAX_BARE` in the task) and only goes down, so add a reason when you touch one. After you add, remove or rename an ignored test, regenerate the inventory and commit it with the change:

```sh
mise run github:workflows:ci-sandbox-ratchets:ignored-tests -- --write
```

Without `--write` the same task fails when the tree and the inventory differ in either direction, which is what CI runs.

The [Wasm fixture test reference](./wasm-fixture-tests.md) maps the ARM64 core, compute and Wasmtime ignored tests to their exact commands, required inputs and acceptance scope.

## Built Wasm components

`trogon-sandbox-wasmcloud-worker`'s `compose_runs_in_wasmtime` tests load the runner, stdio and guest components from `rsworkspace/target/components/sandbox-wasmcloud`. Build them with `mise run sandbox:wasmcloud-runner` before running the worker's tests locally or on the shared bench box. CI builds them in the `Cargo-only Wasm components` job before the tests run.

## File size ratchet

No Rust file under `rsworkspace/crates/sandbox` may exceed `max(1000, its baseline)` lines. `rsworkspace/crates/sandbox/file-size-baseline.json` records the files that were already over 1000 lines and their size then. Those files may not grow, and no other file may cross 1000. To make room, split the file.

```sh
mise run github:workflows:ci-sandbox-ratchets:file-sizes
mise run github:workflows:ci-sandbox-ratchets:file-sizes -- --update
```

The first command checks, and CI runs it. `--update` only lowers entries and drops files that fell to 1000 lines or fewer. It never raises a ceiling or adds a file.

## Clippy bans and nextest profiles

`rsworkspace/clippy.toml` bans a few methods, each with a reason. Add a ban only after the code complies with it.

`rsworkspace/.config/nextest.toml` defines a `ci` profile that reports only failures, shows each failure immediately and again in the final summary, and does not stop at the first failure.

```sh
cargo nextest run --profile ci -p trogon-sandbox-contract
```

Doctests are not run by nextest; run `cargo test --doc` for them.

Most `trogon-sandbox-docker-worker` tests drive the container engine, which removes containers one at a time on rootless Podman. Its test group runs at most 4 of them at once per nextest run, and the `engine-slot` run wrapper (`rsworkspace/.config/nextest-engine-slot.sh`) keeps every nextest run of the same user together at 4 too, through lock files in `$XDG_RUNTIME_DIR/trogon-engine-slots`. A runner that starts each run in its own container must mount that directory into each one. `TROGON_ENGINE_SLOTS` changes the limit. `cargo test` and Bazel do not apply the wrapper.

The `trogon-sandbox-subprocess-worker` tests that start a real lease proxy get it from the `lease-proxy` setup script (`rsworkspace/.config/nextest-lease-proxy.sh`), which builds `trogon-sandbox-egress-proxyd` before the first test starts. Set `SANDBOX_EGRESS_PROXYD` to use a proxy you already built.

## Fuzzing

`rsworkspace/crates/sandbox/trogon-sandbox-egress-proxy/fuzz` holds cargo-fuzz targets `proxied_head` and `chunked_body` for the HTTP request head and chunked body parsers. They reach the parsers through the `fuzzing` feature of the crate, which no other build enables. The `Sandbox Fuzz` workflow (`sandbox-fuzz.yml`) runs each target weekly and on demand and uploads crashing inputs. To run one locally, with `cargo-fuzz` and a nightly toolchain installed:

```sh
cd rsworkspace/crates/sandbox/trogon-sandbox-egress-proxy
cargo +nightly fuzz run proxied_head -- -max_total_time=60
```

## Property tests

Two test binaries of `trogon-sandbox-broker` run random operation sequences:

- `store_parity` runs each sequence against the in-memory and the NATS KV version of a store and requires the same answers. Broker tests mostly use the in-memory stores, so a difference here means those tests can pass on behavior production does not have. It needs a container runtime.
- `quota_accounting_properties` checks that charges, refunds and retries keep the quota counters equal to what is held.

`PROPTEST_CASES` sets the number of sequences, 256 by default. `store_parity` runs a quarter of it, because every step is a round trip to NATS. The `Sandbox Property Tests` workflow (`sandbox-property-tests.yml`) runs both nightly and on demand with more. To do the same locally:

```sh
PROPTEST_CASES=8192 mise run github:workflows:sandbox-property-tests:run
```

A failure prints the shortest failing sequence. Nothing is saved to replay it, so pin that sequence as an ordinary test with the fix.

## Charts and alert rules

The `mise run github:workflows:ci-sandbox-deploy-checks:check-charts` task runs `helm lint` on the umbrella chart and every subchart, `helm template` with the default values and with the authorization settings the chart requires, `promtool check rules` on the rendered PrometheusRule resources, and `promtool test rules` on the files in `devops/helm/charts/trogon-sandbox/ci/rule-tests/`. It needs `helm`, `yq` and `promtool` on the path. Add a `*.test.yaml` beside the others when you add an alert.
