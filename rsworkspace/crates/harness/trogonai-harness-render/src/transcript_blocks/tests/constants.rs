use super::*;

pub(super) const DECISION_TABLE: &str = "| # | Choice | Direct consequences |\n\
        |---|--------|---------------------|\n\
        | 1 | **Change:** on reopen, an unfinished turn gets `turn_interrupted{reason: crash}`; it's never cut | `recovery.json` and `recovery.asked` go away. The adapter handles a turn that ends in a tool call with no result |\n\
        | 8 | **Keep:** forks start only at turn boundaries (or turn 0) | Mid-turn forks deferred |\n";

pub(super) const TRUECOLOR_MARKERS: DiffMarkers<'static> = DiffMarkers {
    added: b"\x1b[38;2;48;164;108m",
    removed: b"\x1b[38;2;229;72;77m",
};
