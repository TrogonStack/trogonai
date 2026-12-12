use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Manifest {
    pub version: u32,
    pub total_bytes: u64,
    pub chunk_size: u32,
    pub compression: &'static str,
    pub chunk_path_template: &'static str,
    pub present_chunks: Vec<u32>,
}
