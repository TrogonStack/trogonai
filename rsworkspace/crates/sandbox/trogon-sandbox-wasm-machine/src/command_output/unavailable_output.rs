#[derive(serde::Serialize)]
pub(super) struct UnavailableOutput {
    pub(super) backend: &'static str,
    pub(super) available: bool,
    pub(super) reason: String,
}
