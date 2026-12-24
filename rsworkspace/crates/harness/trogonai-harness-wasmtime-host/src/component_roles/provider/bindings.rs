//! Generated bindings.

wasmtime::component::bindgen!({
    path: "../../../wit", world: "trogonstack:trogonai-provider/stream-provider@0.1.0",
    with: {
        "trogonstack:trogonai-provider/types": crate::provider_component::trogonstack::trogonai_provider::types,
        "trogonstack:trogonai-invocation/types": crate::invocation_adapter::bindings::trogonstack::trogonai_invocation::types,
        "trogonstack:trogonai-invocation/invocation-context": crate::invocation_adapter::bindings::trogonstack::trogonai_invocation::invocation_context,
    },
    exports: { default: async | store }, require_store_data_send: true,
});
