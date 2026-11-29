wasmtime::component::bindgen!({
    path: "../../../wit",
    world: "trogonstack:trogonai-lsp/language-server@0.1.0",
    with: {
        "wasi:clocks": wasmtime_wasi::p3::bindings::clocks,
    },
    imports: {
        "trogonstack:trogonai-tool/process.[method]running-command.events": store,
    },
    exports: { default: async | store },
    require_store_data_send: true,
});
