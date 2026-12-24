# Verify an embedded Wasm session

Run the Wasmtime host against the built `embed` component with an offline
model provider. From the repository root, validate the WIT contract, build
the components and run the host tests.

```sh
mise run harness:wit-check
mise run harness:components
mise exec -- cargo test --locked --manifest-path rsworkspace/Cargo.toml \
  -p trogonai-harness-wasmtime-host --test typed_embedding --test typed_embedding_permissions
```

In `typed_embedding`, the offline provider returns a known text event. The test
prompts the guest twice with the same request ID, checks that the provider was
called once, then reconnects to the event stream after its last observed
sequence number. The permission tests exercise approval, retry, steering and
cancellation. The tests require the built components and their provenance file.

Use [typed_embedding.rs](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-wasmtime-host/tests/typed_embedding.rs)
as the runnable host example. Install the provider service on an in-memory
`HostState` with `with_provider_service`. Load the built component with
`embed::Embed::instantiate_async` and `embed_linker`. Call `open` on the
exported `agent` interface, then `prompt` on the returned session. Drive the
store with `Store::run_concurrent` while calls or streams are active. Check
the terminal receipt, consume the events, and release the session with
`resource_drop_async`.

For a live integration, install a provider service that authenticates requests
on the host. Select storage through `HostStores`. See the
[session contract](/reference/harness/embedding) for cursor and receipt semantics
and [security boundaries](/architecture/harness/security-boundaries) for the
capabilities the host controls.
