wit_bindgen::generate!({
    inline: "
        package trogonstack:sandbox-wasmcloud-test-guests;

        world hello {
            import wasi:cli/environment@0.3.0;
            import wasi:cli/stdout@0.3.0;
            import wasi:cli/stderr@0.3.0;
            export wasi:cli/run@0.3.0;
        }
    ",
    path: "../../../wit",
    world: "hello",
    generate_all,
});

pub struct Component;

export!(Component);
