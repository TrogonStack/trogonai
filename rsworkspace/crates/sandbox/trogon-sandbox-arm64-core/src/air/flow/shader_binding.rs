#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ShaderBinding {
    pub group: u32,
    pub binding: u32,
    pub read_only: bool,
}
