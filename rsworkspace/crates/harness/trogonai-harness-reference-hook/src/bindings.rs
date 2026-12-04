#[cfg(not(feature = "status"))]
wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-hook/pure-hook",
    generate_all,
});
#[cfg(feature = "status")]
wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-hook/status-hook",
    generate_all,
});
