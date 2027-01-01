//! Generated bindings.

wasmtime::component::bindgen!({
    path: "../../../wit",
    world: "core",
    with: {
        "trogonstack:trogonai-hook/types": crate::component_roles::hook::types,
        "wasi:cli": wasmtime_wasi::p3::bindings::cli,
        "wasi:clocks": wasmtime_wasi::p3::bindings::clocks,
        "wasi:random": wasmtime_wasi::p3::bindings::random,
        "wasi:http": wasmtime_wasi_http::p3::bindings::http,
        "trogonstack:trogonai-provider/types": crate::provider_component::trogonstack::trogonai_provider::types,
        "trogonstack:trogonai-mcp/types": crate::mcp_client_component::trogonstack::trogonai_mcp::types,
        "trogonstack:trogonai-mcp/client": crate::mcp_client_component::trogonstack::trogonai_mcp::client,
        "trogonstack:trogonai-tool/types": trogonai_harness_tool_roles::tool_types::trogonstack::trogonai_tool::types,
    },
    require_store_data_send: true,
});
