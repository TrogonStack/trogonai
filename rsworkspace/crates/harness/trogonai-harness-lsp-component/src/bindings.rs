wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-lsp/language-server",
    generate_all,
});

use super::Component;

export!(Component);
