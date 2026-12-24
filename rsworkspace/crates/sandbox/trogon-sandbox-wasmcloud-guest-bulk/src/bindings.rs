wit_bindgen::generate!({
    inline: "
        package trogonstack:sandbox-wasmcloud-test-guests;

        world bulk {
            import wasi:cli/environment@0.3.0;
            import wasi:cli/stdout@0.3.0;
            import wasi:cli/stderr@0.3.0;
            import wasi:http/types@0.3.0;
            import wasi:http/client@0.3.0;
            import wasi:clocks/monotonic-clock@0.3.0;
            export wasi:cli/run@0.3.0;
        }
    ",
    path: "../../../wit",
    world: "bulk",
    generate_all,
});

pub struct Component;

export!(Component);
