//! Generated bindings.

wasmtime::component::bindgen!({
    path: "../../../wit",
    world: "oauth-storage",
    with: {
        "trogonstack:trogonai/types": crate::core::trogonstack::trogonai::types,
    },
    require_store_data_send: true,
});
