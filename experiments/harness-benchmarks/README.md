# Harness benchmarks

This directory is licensed under the [Apache License 2.0](./LICENSE), like the rest of the
repository, rather than the `experiments/` default.

The [invoice reconciliation pilot](invoice-pilot/README.md) exercises tool scope, loaded skills and task contracts through the native CLI, with recorded Qwen trials.

The [Rust calendar repair pilot](calendar-repair/README.md) compares two kinds of checker feedback and recompiles the saved repairs against a full Gregorian cycle.

## Benchmark thresholds

`thresholds.tsv` is a ceiling for each Criterion benchmark. Run `cargo bench`
for the listed crates, then `mise run harness:bench-check`. A median at or
under the maximum passes. A median above it fails the check.

Columns, separated by tabs: Criterion id, reference median in nanoseconds,
maximum median in nanoseconds, and the one-line contract the benchmark
protects. The reference is the measurement the ceiling was chosen from. The
maximum is what the gate enforces.

The sample size and measurement time are fixed in each bench, so every run
uses the same harness. The machine still differs. The first ceilings were
recorded on a local aarch64 machine, with room above that median so
`ubuntu-latest` can pass. Tighten a ceiling after measuring on that runner.

To change a ceiling on purpose:

1. Run the bench from the repository root:

   ```
   cargo bench --manifest-path rsworkspace/Cargo.toml -p trogonai-harness-tui --bench layout
   ```

2. Read `rsworkspace/target/criterion/<id>/new/estimates.json` and take `.median.point_estimate`.
3. Edit the reference and the maximum in `thresholds.tsv`. Say in the PR why
   the path got slower or faster, not only that the number moved.
4. Run `mise run harness:bench-check` and confirm the row is `PASS`.
