wasmtime::component::bindgen!({
    path: "../../../wit",
    inline: "
            package trogonstack:trogonai-tool-roles;

            world tool-values {
                import trogonstack:trogonai-tool/types@0.2.0;
            }
        ",
    world: "trogonstack:trogonai-tool-roles/tool-values",
});
