wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-telemetry/otlp-exporter",
    generate_all,
});

pub struct Component;

export!(Component);
