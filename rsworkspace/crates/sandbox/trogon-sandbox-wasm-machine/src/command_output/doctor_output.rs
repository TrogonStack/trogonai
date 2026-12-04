#[derive(serde::Serialize)]
pub(super) struct DoctorOutput {
    pub(super) backend: &'static str,
    pub(super) available: bool,
    pub(super) guest_arch: &'static str,
    pub(super) cold_disk_snapshot: bool,
    pub(super) live_mount: bool,
    pub(super) metal: bool,
    pub(super) memory_restore: bool,
}
