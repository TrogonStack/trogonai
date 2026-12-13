# Prepare the scheduler proof tools

Use Git, Rustup and mise. The project pins Python and the proof task pins Lean
with its matching Lake. Run from the repository root on Apple silicon or
x86-64 Linux.

```sh
mise exec github:leanprover/lean4@4.35.0-rc4 -- python3 projects/scheduler-proof/setup.py
mise exec github:leanprover/lean4@4.35.0-rc4 -- python3 projects/scheduler-proof/setup.py --check
```

Setup installs the pinned nightly Rust toolchain and compiler components.
It verifies the Aeneas release bundle and Lean backend cache against
[toolchain.json](toolchain.json) before extraction. Lake downloads the
dependencies and builds the backend. The result lives in
`projects/scheduler-proof/.tools/aeneas`. Later runs check the installation
and leave it in place.

To reuse a trusted installation, export `AENEAS_DIR` before running setup
and verification. Point it to the directory containing `aeneas`, `charon`,
`charon-driver` and `backends/lean` with its compiled Lake dependencies.
With this override setup only checks the installation. Verify its provenance
separately. Rustup must already have the pinned nightly and compiler components.

```sh
rustup toolchain install nightly-2026-09-17 --profile minimal
rustup component add --toolchain nightly-2026-09-17 rustc-dev llvm-tools rust-src rustfmt clippy
```

Return to [the verification commands](README.md#run-the-checks).
