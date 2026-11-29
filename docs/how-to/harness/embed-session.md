# Verify an embedded session

Run from the repository with the pinned tools (run the `cargo` command from `rsworkspace/`):

```sh
mise run harness:wit-check
mise run harness:components
mise exec -- cargo test -p trogonai-harness-wasmtime-host --test typed_embedding --test typed_embedding_permissions -- --nocapture
```

The test loads `rsworkspace/target/components/trogonai-embed.wasm`, installs an offline HTTP
provider through `HostState::with_http_hooks`, opens a session, and prompts the
guest. It checks typed observations, retained command receipts, and replay
after dropping a stream. No provider account or network connection is needed.
Missing component artifacts fail the test.
The permission tests exercise approval, retry, steering, cancellation, and
resource cleanup while a provider request is pending.

Use [typed_embedding.rs](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-wasmtime-host/tests/typed_embedding.rs)
as the runnable Rust host example. `embed::Embed` provides the generated
bindings, `core_linker` supplies the same imports used by the lifecycle world,
and `Store::run_concurrent` drives async component calls and streams. Keep
driving the store while a turn or stream is active. Await a terminal receipt
and consume its events before dropping the resource with `resource_drop_async`.
The host bindings generate async calls even for synchronous WIT accessors,
because the Wasmtime store uses async execution.

For a live integration, replace the offline provider hook with a host-owned
HTTP implementation that enforces your provider policy. Select storage slots
through `HostStores`. Do not grant guest filesystem access to configure a
session. Consult the [contract reference](/reference/harness/embedding) for
permissions, cursor semantics, failure bounds, and redaction responsibilities.
