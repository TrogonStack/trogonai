wasmtime::component::bindgen!({
    path: "../../../wit",
    world: "trogonstack:trogonai-invocation/agent-invocation-client@0.1.0",
    imports: { default: trappable },
    require_store_data_send: true,
});
