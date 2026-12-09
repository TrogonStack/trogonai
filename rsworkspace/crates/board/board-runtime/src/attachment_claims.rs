#[derive(Default, serde::Serialize)]
pub struct AttachmentClaims {
    pub ids: Vec<String>,
    pub same_channel_only: bool,
}
