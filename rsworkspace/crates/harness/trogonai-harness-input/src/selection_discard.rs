//! Letting go of a selection, and saying how much of the text it covered.

use trogonai_harness_host::{Tracer, trace_log};
use trogonai_harness_text::Composer;

use crate::constants::TRACE_SCOPE;

/// Lets go of the selection, saying how much text stopped being selected.
pub fn discard_selection(tracer: &Tracer, composer: &mut Composer, reason: &str) {
    if let Some(dropped_bytes) = composer.selected_text().map(str::len) {
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "selection dropped bytes={dropped_bytes} reason={reason}"
        );
    }
    composer.clear_selection();
}
