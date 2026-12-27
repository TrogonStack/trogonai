use serde::Serialize;

#[derive(Serialize)]
pub(super) struct Unavailable {
    pub(super) backend: &'static str,
    pub(super) available: bool,
    pub(super) reason: String,
}
