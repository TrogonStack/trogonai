Before you finish a change, run the narrowest `mise run check:*` task that
covers it (`mise run check` when it spans stacks), and report the real result,
including failures you did not cause.

For a Rust fix, show that its new test fails without it:
`mise run rust:fix-proof <crate> <test-filter> <file>:<line>[-<end>]` (add
`--base origin/main` when the fix replaced a line). Only `PROVEN` counts.

Before you finish a change under `rsworkspace/crates/sandbox`, run
`mise run github:workflows:ci-sandbox-ratchets:file-sizes` and
`mise run github:workflows:ci-sandbox-ratchets:ignored-tests`. Both take seconds,
and no `check:*` task runs them.

Follow repository ADRs during implementation and review.

When adding, extending or reviewing a sandbox provider, use the
[sandbox provider integration skill](.agents/skills/sandbox-provider-integration/SKILL.md).
Check the upstream API and configuration inventory and distinguish tenant
operations, operator access and real backend verification.

A Rust test that needs NATS uses `trogon_nats::test_support` (see
[ADR 0010](docs/adr/0010-testcontainers-for-infrastructure-tests.md)) and never
spawns `nats-server` itself, so the testcontainers watchdog removes the server
when a run is killed.

In a cloud sandbox whose network policy blocks the `helm` or `skills` downloads,
build the harness components with
`MISE_DISABLE_TOOLS="helm,aqua:helm/helm,npm:skills" mise run harness:components`.
On a local Mac, if `npm:skills` fails its sigstore provenance check, use
`MISE_DISABLE_TOOLS=npm:skills mise run harness:components`. The component tasks
don't need `npm:skills`; only the `skills:*` tasks do.
CLI and TUI tests that register file tools need those components.

The `trogonai-harness-agent` tests need only the ten file tool components: build them
with `mise run harness:file-tool-components`. Without them a cargo run reports those
tests as ignored; the pull request job sets `TROGONAI_REQUIRE_TOOL_COMPONENTS=1`,
which fails the build instead.

The real-bubblewrap tests in `trogon-sandbox-subprocess-worker` skip with a message
when `bwrap`, `python3` or (in the guest) `curl` is missing. Set `TROGONAI_REQUIRE_BWRAP=1`
to make that a failure, so a run meant to exercise the sandbox cannot pass without
doing so. CI sets it in the "Real-bubblewrap tests" job of `ci-sandbox-conformance.yml`
(`ci:full` on a pull request). The shared bench box's builder image has no bubblewrap:
run these tests there with `--host-native`, not in the builder container.

The `trogon-sandbox-wasmcloud-worker` tests that compose guests in wasmtime load
`rsworkspace/target/components/sandbox-wasmcloud`, which `mise run sandbox:wasmcloud-runner`
builds. Run that task before a scoped worker test run, locally and on the shared bench box.

When an experiment or benchmark compares conditions, follow the
[run controlled experiments](.agents/skills/run-controlled-experiments/SKILL.md)
skill and the Measurements section of `experiments/README.md`.

For mise automation layout, also follow the shared
[mise tasks and shared code ADR](https://github.com/straw-hat-team/adr/blob/main/src/adrs/6647967335/README.md)
and [reserved repository directories ADR](https://github.com/straw-hat-team/adr/blob/main/src/adrs/9316364013/README.md).

Shared agent skills live in `.agents/skills`, and `.claude/skills` links to it.
Add one with `mise run skills:add <source> <skill>`, which records it in
`skills-lock.json`; commit both, and never edit an added skill by hand. Name
personal skills `internal-*` so git ignores them.

This repository is Apache-2.0. Declare `license = "Apache-2.0"` in the
`Cargo.toml` of every new first-party crate, without asking. Ask first only when
a crate copies third-party source under another license.

JavaScript and TypeScript across this repository are ESM-only: never add `.cjs`
or `.cts` files, `require()`, or `module.exports`; set `"type": "module"` in
every `package.json`; and pass `--input-type=module` for inline `node -e`
snippets that use `import`. Pin Node.js and pnpm versions only in
`.config/mise/config.toml` and install them in workflows via `jdx/mise-action`.
