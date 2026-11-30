//! Generated bindings.

wasmtime::component::bindgen!({
    path: "../../../wit", world: "trogonstack:trogonai-mcp/mcp-server-next@0.1.0",
    exports: { default: async | store }, require_store_data_send: true,
});
