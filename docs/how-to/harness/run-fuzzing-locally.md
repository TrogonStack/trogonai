# Run fuzzing locally

Fuzzing needs the pinned nightly toolchain and cargo-fuzz, which mise
installs. The tasks and their settings are listed in the
[fuzzing reference](/reference/harness/fuzzing).

## Replay the seeds

The `CI Harness` workflow replays the seeds on pull requests that touch the fuzz
crate. Replaying them locally finds the same failures before you push.

This needs no fuzzer. It is the seed replay that `harness:fuzz-check` runs:

```sh
mise exec -- cargo test --manifest-path rsworkspace/fuzz/trogonai-harness-fuzz/Cargo.toml
```

To replay one target's seeds:

```sh
mise exec -- cargo test --manifest-path rsworkspace/fuzz/trogonai-harness-fuzz/Cargo.toml url_policy::tests::seeds_pass_every_property
```

## Fuzz every target briefly

```sh
mise run harness:fuzz
```

Each target runs for `FUZZ_SECONDS` seconds, 30 by default, starting
from its committed seeds and whatever is already in `rsworkspace/fuzz/trogonai-harness-fuzz/corpus/<target>/`.

## Fuzz one target for longer

```sh
FUZZ_TARGET=url_policy FUZZ_SECONDS=600 mise run harness:fuzz-run
```

New coverage lands in `rsworkspace/fuzz/trogonai-harness-fuzz/corpus/<target>/`. Both that directory and
`rsworkspace/fuzz/trogonai-harness-fuzz/artifacts/` are ignored by git, so a local run never changes what is
committed.

## Shrink a local corpus

```sh
FUZZ_TARGET=url_policy mise run harness:fuzz-minimize
```

## When it finds a crash

The run stops and prints the path of the crash file under
`rsworkspace/fuzz/trogonai-harness-fuzz/artifacts/<target>/`. Follow
[Turn a fuzz crash into a seed](/how-to/harness/turn-a-fuzz-crash-into-a-seed).
