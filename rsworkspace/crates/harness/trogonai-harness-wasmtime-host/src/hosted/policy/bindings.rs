pub(super) mod legacy {
    wasmtime::component::bindgen!({
        path: "../../../wit",
        world: "hosted-policy-plugin",
    });
}

pub(super) mod context {
    wasmtime::component::bindgen!({
        path: "../../../wit",
        world: "hosted-context-policy-plugin",
    });
}
