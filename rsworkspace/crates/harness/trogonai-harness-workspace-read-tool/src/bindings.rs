wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-tool/workspace-read-tool",
    generate_all,
});

use trogonstack::trogonai_tool::types::Outcome;

/// An answer the model corrects its next call from.
///
/// A call the model can correct is answered, not failed: the host carries
/// a failure's kind across the boundary but not its words.
pub(crate) fn refusal(body: String) -> Outcome {
    Outcome {
        content: body,
        images: Vec::new(),
        is_error: true,
        touched_paths: Vec::new(),
        coverage: None,
        read: None,
        observations: None,
    }
}
