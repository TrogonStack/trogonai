//! Generated bindings.

wasmtime::component::bindgen!({
    path: "../../../wit", world: "trogonstack:trogonai-hook/status-hook@0.2.0",
    exports: { default: async | store }, require_store_data_send: true,
});
