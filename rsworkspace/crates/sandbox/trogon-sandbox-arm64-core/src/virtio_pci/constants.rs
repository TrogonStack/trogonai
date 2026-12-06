use super::Profile;

pub(crate) const ECAM: u64 = 0x40_1000_0000;
pub(crate) const ECAM_BYTES: u64 = 0x1000_0000;
pub(crate) const BAR_WINDOW: u64 = 0x1000_0000;
pub(crate) const BAR_WINDOW_BYTES: u64 = 0x2eff_0000;
pub(super) const BAR_BYTES: u32 = 0x4000;
pub(super) const NOTIFY: u64 = 0x1000;
pub(super) const ISR: u64 = 0x2000;
pub(super) const CONFIG: u64 = 0x3000;
pub(crate) const BLOCK_FUNCTION: u64 = 1 << 15;
pub(crate) const NET_FUNCTION: u64 = 2 << 15;
pub(crate) const GPU_FUNCTION: u64 = 3 << 15;
pub(super) const FEATURES_OK: u8 = 8;
pub(super) const DRIVER_OK: u8 = 4;
pub(super) const NEEDS_RESET: u8 = 64;
pub(crate) const BLOCK: Profile = Profile {
    function: BLOCK_FUNCTION,
    device: 2,
    class: 1,
    config_size: 24,
    features: (1 << 32) | (1 << 9) | (1 << 6) | (1 << 2) | (1 << 1),
};
pub(crate) const NET: Profile = Profile {
    function: NET_FUNCTION,
    device: 1,
    class: 2,
    config_size: 12,
    features: (1 << 32) | (1 << 16) | (1 << 5) | (1 << 3),
};
pub(crate) const GPU: Profile = Profile {
    function: GPU_FUNCTION,
    device: 0x50,
    class: 3,
    config_size: 64,
    features: 1 << 32,
};
