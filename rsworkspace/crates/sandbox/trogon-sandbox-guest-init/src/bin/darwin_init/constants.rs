pub(super) const ACTOR_ENV: &str = "TROGON_SANDBOX_GUEST_PHASE_DIAGNOSTICS";

#[cfg(target_os = "macos")]
pub(super) const GET_FLAGS: libc::c_ulong = 0xc020_6911;
#[cfg(target_os = "macos")]
pub(super) const SET_FLAGS: libc::c_ulong = 0x8020_6910;
#[cfg(target_os = "macos")]
pub(super) const ADD_ADDRESS: libc::c_ulong = 0x8040_691a;
#[cfg(target_os = "macos")]
pub(super) const CONTROL: [u8; 4] = [192, 0, 2, 1];
#[cfg(target_os = "macos")]
pub(super) const GATEWAY: [u8; 4] = [10, 0, 2, 2];
