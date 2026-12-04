wasmtime::component::bindgen!({
    path: "../../../wit",
    world: "trogonstack:trogonai-contract/contract-approver@0.1.0",
    with: {
        "trogonstack:trogonai-contract/types":
            crate::contract_checker::bindings::trogonstack::trogonai_contract::types,
    },
    exports: { default: async | store },
    require_store_data_send: true,
});
