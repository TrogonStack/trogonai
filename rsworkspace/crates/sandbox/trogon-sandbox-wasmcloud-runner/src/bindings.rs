wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:sandbox-wasmcloud/runner",
    generate_all,
});

pub struct Component;

export!(Component);
