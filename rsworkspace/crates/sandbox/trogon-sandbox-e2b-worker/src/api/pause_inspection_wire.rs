use serde::Deserialize;

use super::pause_mode_wire::PauseModeWire;

/// The evidence a sandbox detail response can supply after a conflicting pause.
#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub(super) enum PauseInspectionWire {
    Paused {
        #[serde(rename = "sandboxID")]
        sandbox_id: String,
        #[serde(rename = "pauseMode", default)]
        pause_mode: Option<PauseModeWire>,
    },
    Running {
        #[serde(rename = "sandboxID")]
        sandbox_id: String,
    },
    #[serde(other)]
    Other,
}
