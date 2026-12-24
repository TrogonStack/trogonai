wasmtime::component::bindgen!({
    path: "../../../wit",
    world: "trogonstack:trogonai-tool/process-tool@0.2.0",
    with: {
        "trogonstack:trogonai-tool/types": crate::tool_types::trogonstack::trogonai_tool::types,
        "trogonstack:trogonai-invocation/types": crate::invocation_adapter::bindings::trogonstack::trogonai_invocation::types,
        "trogonstack:trogonai-invocation/invocation-context": crate::invocation_adapter::bindings::trogonstack::trogonai_invocation::invocation_context,
    },
    imports: {
        "trogonstack:trogonai-tool/process.[method]running-command.events": store,
    },
    exports: { default: async | store },
    require_store_data_send: true,
});
