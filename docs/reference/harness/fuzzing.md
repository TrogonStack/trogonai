# Fuzzing reference

The fuzz crate, its inputs, tasks, and settings. The crate lives at `rsworkspace/fuzz/trogonai-harness-fuzz`, and every path on this page is relative to it.
For how these fit
together, see [How fuzzing works](/architecture/harness/fuzzing).

## Targets

| Target | Property module | Committed seeds | `harness:fuzz-check` | `harness:fuzz` | `-max_len` |
| --- | --- | --- | --- | --- | --- |
| `terminal_grid` | `src/terminal_grid.rs` | yes | seed replay | yes | 4096 |
| `url_policy` | `src/url_policy.rs` | yes | seed replay | yes | 4096 |
| `command_lex` | `src/command_lex.rs` | yes | seed replay | yes | 4096 |
| `command_classification` | `src/command_classification.rs` | yes | seed replay | yes | 4096 |
| `mcp_wire` | `src/mcp_wire.rs` | yes | seed replay | yes | 4096 |
| `acp_frames` | `src/acp_frames.rs` | yes | seed replay | yes | 4096 |
| `chat_completions_stream` | `src/chat_completions_stream.rs` | yes | seed replay | yes | 4096 |
| `gateway_stream` | `src/gateway_stream.rs` | yes | seed replay | yes | 4096 |
| `markdown_inline` | `src/markdown_inline.rs` | yes | seed replay and a 30 second fuzz run | yes | 16384 |
| `markdown_stream` | `src/markdown_stream.rs` | yes | seed replay and a 30 second fuzz run | yes | 16384 |

## Files and directories

| Path | In git | Contents |
| --- | --- | --- |
| `Cargo.toml` | yes | The `trogonai-harness-fuzz` crate, its own workspace, and a `[[bin]]` entry per target |
| `Cargo.lock` | yes | Locked dependencies for the fuzz crate |
| `fuzz_targets/<target>.rs` | yes | libFuzzer entry point: `fuzz_target!(\|input: Input\| check(&input))` |
| `src/<target>.rs` | yes | `Input` type, property functions, `check`, and tests including `seeds_pass_every_property` |
| `src/seeds.rs` | yes | `replay`, which decodes every file in `seeds/<target>/` and calls `check` |
| `seeds/<target>/` | yes | Committed seeds, one raw input per file |
| `corpus/<target>/` | no | Corpus the fuzzer grows; local to each checkout |
| `artifacts/<target>/` | no | Crash, timeout, and slow inputs written by libFuzzer |
| `target/`, `coverage/` | no | Build and coverage output |

## Seed replay

`seeds_pass_every_property` calls `crate::seeds::replay("<target>", check)`.
For each file in `seeds/<target>/`, sorted by name, it decodes the bytes
with `Input::arbitrary_take_rest` and calls `check`. The Markdown targets take
`&str`, and their tests replay with `String`, whose `arbitrary_take_rest`
decodes the same bytes: the longest valid UTF-8 prefix.

| Condition | Result |
| --- | --- |
| `seeds/<target>/` is missing | Test panics with the directory and the I/O error |
| `seeds/<target>/` is empty | Test panics: `<dir> holds no seeds` |
| A file does not decode | Test panics: `<file> no longer decodes (<error>); regenerate it from a fresh crash or delete it` |
| `check` panics on a decoded seed | Test fails with the property's assertion |

## mise tasks

| Task | Arguments and environment | Does |
| --- | --- | --- |
| `harness:fuzz` | `FUZZ_SECONDS` (default 30) | Runs `harness:fuzz-run` for every target in the `harness:fuzz` column in turn |
| `harness:fuzz-promote` | `<target> <crash> <name>` | Copies `<crash>` to `seeds/<target>/<name>`, then runs `<target>::tests::seeds_pass_every_property` and prints `Reproduces` or `Does not reproduce` |
| `harness:fuzz-run` | `FUZZ_TARGET` (required), `FUZZ_SECONDS` (default 600) | `cargo fuzz run --fuzz-dir . <target> corpus/<target> seeds/<target>` with the libFuzzer options below; `-max_len` depends on the target |
| `harness:fuzz-minimize` | `FUZZ_TARGET` (required) | `cargo fuzz cmin --fuzz-dir . <target> corpus/<target>`; does nothing when the corpus directory is missing |
| `harness:fuzz-check` | none | `cargo fmt --check` and `cargo test` in the fuzz crate, then `harness:fuzz-run` for 30 seconds on each Markdown target |

`harness:fuzz-promote` rejects an unknown target, a missing crash file, a name that
does not match `^[a-z0-9][a-z0-9._-]*$`, and a name that already exists.

Every fuzz task sets `RUSTFLAGS="--cap-lints warn"`. The tasks that fuzz run
cargo-fuzz `0.13.2` on the `nightly-2026-10-03` toolchain; the seed replays
use the pinned stable toolchain.

## libFuzzer options

| Option | Value |
| --- | --- |
| `-max_total_time` | `FUZZ_SECONDS`; `harness:fuzz-check` sets 30 |
| `-max_len` | 16384 for `markdown_inline` and `markdown_stream`, 4096 for every other target |
| `-timeout` | 10 |

The `-max_len` choice is a `case` on the target in `harness:fuzz-run`,
so every task that fuzzes agrees.

cargo-fuzz adds `-artifact_prefix=artifacts/<target>/`. When no corpus
directory is passed, it uses `corpus/<target>/`. libFuzzer writes new
inputs only to the first corpus directory, which is `corpus/<target>/` in
`harness:fuzz-run`.

## Continuous integration

The `CI Harness` workflow (`.github/workflows/ci-harness.yml`) runs `harness:fuzz-check` on pull requests that touch the harness crates, the fuzz crate or the fuzz tasks, and on pushes to `main` that do. It runs the format check, replays every seed through `cargo test`, then fuzzes each Markdown target for 30 seconds. When the job fails, it uploads `artifacts/` as `harness-fuzz-artifacts`.

No workflow runs `harness:fuzz` or `harness:fuzz-run` on a schedule, so there is no shared corpus. Each checkout grows its own `corpus/<target>/` directory, which is ignored by git. When a local run finds a crash, keep it by promoting it to a seed with `harness:fuzz-promote`; see [Turn a fuzz crash into a seed](/how-to/harness/turn-a-fuzz-crash-into-a-seed).
