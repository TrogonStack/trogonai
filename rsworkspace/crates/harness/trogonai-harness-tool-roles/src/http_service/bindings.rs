wasmtime::component::bindgen!({
    path: "../../../wit",
    world: "trogonstack:trogonai-tool/http-tool@0.2.0",
    with: {
        "wasi:clocks": wasmtime_wasi::p3::bindings::clocks,
        "wasi:random": wasmtime_wasi::p3::bindings::random,
        "wasi:http": wasmtime_wasi_http::p3::bindings::http,
        "trogonstack:trogonai-tool/types": crate::tool_types::trogonstack::trogonai_tool::types,
        "trogonstack:trogonai-invocation/types": crate::invocation_adapter::bindings::trogonstack::trogonai_invocation::types,
        "trogonstack:trogonai-invocation/invocation-context": crate::invocation_adapter::bindings::trogonstack::trogonai_invocation::invocation_context,
    },
    exports: { default: async | store },
    require_store_data_send: true,
});
