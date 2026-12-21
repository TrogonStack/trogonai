# Prepare the scheduler proof tools

Use Git, Rustup and mise on Apple silicon or x86-64 Linux. From the
repository root, run

```sh
mise exec github:leanprover/lean4@4.35.0-rc4 -- python3 projects/scheduler-proof/setup.py
mise exec github:leanprover/lean4@4.35.0-rc4 -- python3 projects/scheduler-proof/setup.py --check
```

Setup installs the pinned nightly Rust compiler and components. It checks
the archive's SHA-256 against [toolchain.json](toolchain.json) before
unpacking the Aeneas release into `projects/scheduler-proof/.tools/aeneas`.
The proof uses Charon and its driver from that bundle and Lean from mise.
Later runs check the existing installation.

To reuse trusted binaries, set `AENEAS_DIR` to the directory containing
`charon` and `charon-driver` before setup and verification. With this
override, setup checks the installed tools and skips the download. Verify
their provenance separately and prepare the matching Rust toolchain first.

```sh
rustup toolchain install nightly-2026-09-17 --profile minimal
rustup component add --toolchain nightly-2026-09-17 rustc-dev llvm-tools rust-src rustfmt clippy
```

Return to [the verification commands](README.md#run-the-checks).
