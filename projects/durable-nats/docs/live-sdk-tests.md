# Run the live SDK search tests

Each SDK has one test that runs `promise.search` (state filter, tag filter,
cursor paging) and batch replay over Connect-RPC against a real `connect-serve`
process and a NATS container. They need Docker and a built server
(`cargo build` in `durable-execution`), and stay skipped in the default runs.

| SDK | Command, from the SDK directory |
| --- | --- |
| Rust (`sdks/rust/durable-nats-sdk`) | `cargo test --test live_search_test -- --include-ignored` |
| TypeScript (`sdks/ts`) | `DURABLE_NATS_E2E=1 pnpm exec vitest run test/liveSearch.test.ts` |
| Python (`sdks/python`) | `DURABLE_NATS_E2E=1 uv run --extra dev python -m pytest tests/test_live_search.py` |
| Elixir (`sdks/elixir/durable_nats_sdk`) | `mix test --include e2e test/e2e/live_search_e2e_test.exs` |

Each SDK documents its other live tests in its `docs/testing.md` (Rust, Python,
TypeScript) or `README.md` (Elixir).
