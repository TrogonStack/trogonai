wasmtime::component::bindgen!({
    path: "../../../wit",
    world: "trogonstack:trogonai-contract/contract-checker@0.1.0",
    with: {
        "wasi:clocks": wasmtime_wasi::p3::bindings::clocks,
        "trogonstack:trogonai-tool/types":
            crate::language_services::bindings::trogonstack::trogonai_tool::types,
        "trogonstack:trogonai-tool/execution-values":
            crate::language_services::bindings::trogonstack::trogonai_tool::execution_values,
        "trogonstack:trogonai-tool/process":
            crate::language_services::bindings::trogonstack::trogonai_tool::process,
        "trogonstack:trogonai-tool/workspace-read":
            crate::language_services::bindings::trogonstack::trogonai_tool::workspace_read,
    },
    exports: { default: async | store },
    require_store_data_send: true,
});
