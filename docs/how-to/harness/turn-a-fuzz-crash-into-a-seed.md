# Turn a fuzz crash into a seed

A crashing input becomes a committed seed so the bug stays covered by the
normal tests. For why crashes are promoted instead of kept as files, see
[How fuzzing works](/architecture/harness/fuzzing).

## Get the crash file

Use the path libFuzzer printed, under
`rsworkspace/fuzz/trogonai-harness-fuzz/artifacts/<target>/`.

## Promote it

```sh
mise run harness:fuzz-promote <target> <path-to-crash-file> <short-bug-name>
```

For example:

```sh
mise run harness:fuzz-promote terminal_grid rsworkspace/fuzz/trogonai-harness-fuzz/artifacts/terminal_grid/crash-3f2a split-utf8-on-can
```

`<target>` is the file name under `rsworkspace/fuzz/trogonai-harness-fuzz/fuzz_targets/` without `.rs`. Name the
bug by what goes wrong, in lowercase with dashes.

The task copies the file to `rsworkspace/fuzz/trogonai-harness-fuzz/seeds/<target>/<short-bug-name>` and runs
that target's seed replay. Expect `Reproduces` until the bug is fixed.

If it prints `Does not reproduce`, the bug may already be fixed on your branch,
or the crash came from a timeout or out-of-memory report rather than a failed
property. Keep the seed when it still exercises something worth guarding, and
delete it otherwise.

## Fix the bug and commit

1. Fix the code until the replay passes:

   ```sh
   mise exec -- cargo test --manifest-path rsworkspace/fuzz/trogonai-harness-fuzz/Cargo.toml <target>::tests::seeds_pass_every_property
   ```

2. Commit the fix together with the new seed file.
