wasmtime::component::bindgen!({
    path: "../../../wit/deps/trogonstack-trogonai-script-0.3.0",
    world: "script-sandbox",
    imports: { default: trappable },
    exports: { default: async | store },
});
