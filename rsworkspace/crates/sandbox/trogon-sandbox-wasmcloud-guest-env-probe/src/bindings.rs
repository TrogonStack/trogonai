wit_bindgen::generate!({
    inline: "
        package trogonstack:sandbox-wasmcloud-test-guests;

        world env-probe {
            import wasi:cli/environment@0.3.0;
            export wasi:cli/run@0.3.0;
        }
    ",
    path: "../../../wit",
    world: "env-probe",
    generate_all,
});

pub struct Component;

export!(Component);
