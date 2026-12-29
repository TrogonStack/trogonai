//! Generated bindings.

wasmtime::component::bindgen!({
    path: "../../../wit",
    world: "hosted-acp",
    with: {
        "trogonstack:trogonai-hook/types": crate::component_roles::hook::types,
        "wasi:cli": wasmtime_wasi::p3::bindings::cli,
        "wasi:clocks": wasmtime_wasi::p3::bindings::clocks,
        "wasi:random": wasmtime_wasi::p3::bindings::random,
    },
    require_store_data_send: true,
});
