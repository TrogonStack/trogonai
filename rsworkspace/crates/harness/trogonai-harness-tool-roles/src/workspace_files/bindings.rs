wasmtime::component::bindgen!({
    path: "../../../wit",
    world: "trogonstack:trogonai-tool/workspace-mutation-tool@0.2.0",
    with: {
        "trogonstack:trogonai-tool/types": crate::tool_types::trogonstack::trogonai_tool::types,
    },
    require_store_data_send: true,
});
