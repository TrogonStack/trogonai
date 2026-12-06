wasmtime::component::bindgen!({
    path: "../../../wit",
    world: "trogonstack:trogonai-tool/workspace-mutation-tool@0.2.0",
    with: {
        "trogonstack:trogonai-tool/types": crate::tool_types::trogonstack::trogonai_tool::types,
        "trogonstack:trogonai-tool/workspace-read": crate::workspace_files::bindings::trogonstack::trogonai_tool::workspace_read,
        "trogonstack:trogonai-tool/workspace-mutate": crate::workspace_files::bindings::trogonstack::trogonai_tool::workspace_mutate,
        "trogonstack:trogonai-invocation/types": crate::invocation_adapter::bindings::trogonstack::trogonai_invocation::types,
        "trogonstack:trogonai-invocation/invocation-context": crate::invocation_adapter::bindings::trogonstack::trogonai_invocation::invocation_context,
    },
    exports: { default: async | store },
    require_store_data_send: true,
});
