wasmtime::component::bindgen!({
    path: "../../../wit",
    world: "trogonstack:trogonai-model-call/model-call-plugin@0.1.0",
    exports: { default: async | store },
    require_store_data_send: true,
});
