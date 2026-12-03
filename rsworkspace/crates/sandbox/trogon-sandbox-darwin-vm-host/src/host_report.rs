use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct HostReport {
    pub(crate) backend: &'static str,
    pub(crate) guest_arch: &'static str,
    pub(crate) available: bool,
    pub(crate) cold_disk_snapshot: bool,
    pub(crate) live_mount: bool,
    pub(crate) metal: bool,
    pub(crate) model_relay: bool,
    pub(crate) git_relay: bool,
    pub(crate) memory_restore: bool,
}
