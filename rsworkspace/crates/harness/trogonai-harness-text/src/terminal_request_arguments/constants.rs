use super::TerminalModelPayloadMapping;

pub(super) const TERMINAL_MODEL_PAYLOAD_MAPPINGS: [TerminalModelPayloadMapping; 4] = [
    TerminalModelPayloadMapping {
        kind: "text",
        model_field: "text",
        internal_field: "text",
    },
    TerminalModelPayloadMapping {
        kind: "keys",
        model_field: "keys",
        internal_field: "keys",
    },
    TerminalModelPayloadMapping {
        kind: "controls",
        model_field: "controls",
        internal_field: "controls",
    },
    TerminalModelPayloadMapping {
        kind: "paste",
        model_field: "paste",
        internal_field: "text",
    },
];

pub(super) const LEGACY_TERMINAL_ACTIONS: &[&str] = &[
    "exec", "start", "read", "screen", "write", "wait", "monitor", "inspect", "list", "resize", "signal", "close",
];
