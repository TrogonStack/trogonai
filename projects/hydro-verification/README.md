# Hydro verification

Status: experimental, local only

This development-only project uses [Hydro](https://hydro.run/) to enumerate finite
client command orderings and test the actual scheduler domain deciders for each
order. The harness depends on the production domain crate through Cargo.

From the repository root:

```sh
mise run verification:hydro
```

Or explicitly launch it through Bazel:

```sh
mise exec bazel -- bazel run //projects/hydro-verification:verify
```

Install the pinned compiler with `mise install rust@1.98.1` if needed. The first
run compiles Hydro and its generated simulation libraries. The project has its
own Cargo lock and compiler pin because Hydro requires a newer Rust compiler
than the production workspace. Production crates do not depend on this project.
Both entrypoints refuse to run when `CI` or `GITHUB_ACTIONS` is nonempty.
The Bazel target is tagged `manual`, so wildcard builds and tests omit it.
Bazel stages a local launcher for the same mise/Cargo suite; the Rust tests and
Hydro-generated libraries are built by Cargo rather than native Bazel actions.

Read [Verify scheduler decisions with Hydro](../../docs/how-to/verify-scheduler-with-hydro.md)
for the actual implementation calls, assertions, and finite scenario bounds.

## Check proof funding and lease races

Run the local check from the repository root with both workspaces' pinned
toolchains and Buf installed.

```sh
mise run --skip-tools verification:proof-orders
```

[Hydro](tests/proof_orders.rs) enumerates the six ways to merge client
sequences `AB` and `CD` while preserving each client's order. The
[verification test](../../rsworkspace/crates/verification/trogon-verification/tests/proof_orders.rs)
requires every order exactly once. It pairs each funding order with every
expiry order for 36 histories.

| Stage | Client AB | Client CD |
| --- | --- | --- |
| Funding at time 0 | Request Lean work, then Finch tries to lease the funded task | Request Hydro work, then Wren tries to lease the funded task |
| Expiry at time 2 | Submit under generation 1, then deliver the original timer for time 1 | Expire the renewed lease, then let the same holder take generation 2 |

Each request costs 40 of the 60 available units. The winning request produces
an immediate offer. The first lease lasts until time 1 and renews to time 2
before the expiry stage begins. Generation 1 must fail at its deadline and
after replacement. A generation 2 submission must succeed.

The test calls the production proof decisions and rebuilds the view and
pending commands after every accepted event. It covers the fixed command sequences
above. JetStream conflicts, retries by command ID and artifact storage require
[separate integration tests](../../rsworkspace/crates/verification/trogon-verification/tests/proof_recovery.rs).
The launcher refuses to run under CI and leaves Scheduler evidence separate.
