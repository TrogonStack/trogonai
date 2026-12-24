wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:sandbox-wasmcloud/stdio-capture",
    generate_all,
});

pub struct Component;

export!(Component);
