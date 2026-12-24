wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-contract/contract-approver",
    generate_all,
});

use super::Component;

export!(Component);
