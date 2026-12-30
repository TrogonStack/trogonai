# trogonai_dylint

This crate holds Rust policy lints developed in this repository. Cargo Dylint
loads it alongside the shared
[`trogon_dylint_lints`](https://github.com/TrogonStack/rusty-monorepo/tree/main/crates/trogon_dylint_lints)
library. The Bazel driver links both libraries and calls the same local
`register` function. Each lint name must belong to exactly one library.

## Enable `manual_thiserror_from`

Add this crate attribute to enable the rule during Dylint runs. The Scheduler
domain and service crates opt in.

```rust
#![cfg_attr(dylint_lib = "trogonai_dylint", deny(manual_thiserror_from))]
```

The lint flags a direct `Result::map_err` wrapper immediately followed by `?`
when a local `thiserror` error has a unique matching source. For example,
`input.map_err(|source| ReadError::Read { source })?` becomes `input?` with
this declaration.

```rust
#[derive(Debug, thiserror::Error)]
enum ReadError {
    #[error("read failed")]
    Read {
        #[from]
        source: std::io::Error,
    },
}
```

`#[from]` also marks the field as the error source. When the field already
has `#[from]`, the diagnostic only suggests removing the wrapper. Tuple
constructors such as `.map_err(ReadError::Read)?` work the same way.

Keep explicit mappings when variants share a source type, the closure adds
context or has side effects, or a custom `From` implementation controls the
conversion. The rule skips generic error types, optional sources and mappings
that return a `Result` directly.

## Test the lint

Run the UI tests from the repository root with the pinned nightly and lockfile.

```bash
mise run github:workflows:ci-dylint:dylint-lockfile-check
```

The examples under `examples/` cover diagnostics and accepted code. Compare
changes to the expected `.stderr` output when editing a diagnostic. To run
the policy lints against the Scheduler crates, use the scoped CI task.

```bash
DYLINT_PACKAGES="trogon-scheduler-domain trogon-scheduler" mise run github:workflows:ci-dylint:rust-dylint
```

This crate has its own Cargo workspace. Keep the nightly in
`rust-toolchain.toml` aligned with the shared library because both run in
the same compiler process.
