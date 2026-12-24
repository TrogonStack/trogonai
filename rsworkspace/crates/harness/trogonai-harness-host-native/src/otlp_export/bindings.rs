wasmtime::component::bindgen!({
    path: "../../../wit",
    world: "trogonstack:trogonai-telemetry/otlp-exporter@0.1.0",
    with: {
        "wasi:clocks": wasmtime_wasi::p3::bindings::clocks,
        "wasi:random": wasmtime_wasi::p3::bindings::random,
        "wasi:http": wasmtime_wasi_http::p3::bindings::http,
    },
    exports: { default: async | store },
    require_store_data_send: true,
});
