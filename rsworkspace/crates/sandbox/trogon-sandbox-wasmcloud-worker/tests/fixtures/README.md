# Test fixtures

## `hello-guest.wasm` and `composed-bulk.wasm`

Prebuilt components. `hello-guest.wasm` is a small `wasi:cli/run` guest. `composed-bulk.wasm` is the
runner, the stdio capture component and a bulk-output guest composed with no memory cap.

Rust embeds absolute build paths in the binaries (panic locations and debug strings), so rebuild them
with path remapping and check the result before committing:

```sh
SYSROOT="$(rustc --print sysroot)"
export RUSTFLAGS="--remap-path-prefix=$HOME=/home/user \
  --remap-path-prefix=$SYSROOT=/rustc-sysroot \
  --remap-path-prefix=$CARGO_HOME=/cargo \
  --remap-path-prefix=$PWD=/src"

cargo build --release --target wasm32-unknown-unknown
wasm-tools component new <core>.wasm -o <name>.wasm      # per guest, runner and stdio crate
wac compose compose.wac --dep local:stdio-capture=... --dep local:bulk-guest=... \
  --dep local:runner=... -o composed-bulk.wasm
wasm-tools validate --features cm-async composed-bulk.wasm

strings -n 6 *.wasm | grep -E '^/(Users|home|Volumes)/'   # must print nothing
```

rustc applies the last matching flag, so list broad prefixes first and specific ones after. If `$HOME`,
the cargo home or the toolchain live under a different root on your machine (a separate volume, a
resolved symlink), add a flag for that root before the others.

## `washlet_*.json`

Wire payloads from a wash host, with host identity replaced by placeholders (`00000000-0000-4000-8000-000000000001`,
`example-host`). Keep any new capture generic in the same way.
