use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum PauseModeWire {
    Full,
    #[serde(other)]
    Other,
}
