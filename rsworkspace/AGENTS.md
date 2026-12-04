Always use `enum` over booleans in the edges such as HTTP, gRPC, Databases, etc,

Before you finish a change, run `cargo test -p <crate> --all-features` from `rsworkspace` for every crate you changed, after `mise run check:rust`, and say which ones you ran. `check:rust` runs only Clippy and rustfmt, not tests.
