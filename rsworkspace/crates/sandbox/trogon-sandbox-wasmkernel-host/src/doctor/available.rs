use serde::Serialize;

#[derive(Serialize)]
pub(super) struct Available {
    pub(super) backend: &'static str,
    pub(super) available: bool,
    pub(super) guest_arch: &'static str,
    pub(super) kernel_sha256: String,
    pub(super) image_sha256: String,
    pub(super) cpus: u32,
    pub(super) memory_mib: u64,
    pub(super) egress: &'static str,
    pub(super) save: bool,
}
