wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-contract/contract-checker",
    generate_all,
});

use super::Component;

export!(Component);
