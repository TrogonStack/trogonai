# Vendored WASI WIT

The `package.wit` files in this directory are the official OCI-published WASI
0.3.0 packages listed by the WASI 0.3.0 specification:

- `wasi:cli@0.3.0`
- `wasi:clocks@0.3.0`
- `wasi:filesystem@0.3.0`
- `wasi:http@0.3.0`
- `wasi:random@0.3.0`
- `wasi:sockets@0.3.0`

Source specification and proposal repository:
<https://github.com/WebAssembly/WASI/tree/v0.3.0>

Registry package list:
<https://github.com/WebAssembly/WASI/blob/v0.3.0/specifications/wasi-0.3.0/Overview.md>

The packages were resolved from the default WebAssembly package registry with:

```sh
wkg wit fetch --type wit wit
```

The adjacent `LICENSE.md` is copied verbatim from
<https://github.com/WebAssembly/WASI/blob/v0.3.0/LICENSE.md>.
