/// Reserved child descriptor for an inherited handle, kept above the usual 0–2.
pub const PREFERRED_INHERITED_FD_TARGET: i32 = 64;

pub(super) const STDIN_FILENO: i32 = 0;

pub(super) const STDOUT_FILENO: i32 = 1;

pub(super) const STDERR_FILENO: i32 = 2;

pub(super) const POSIX_SPAWN_CLOEXEC_DEFAULT: i32 = 0x4000;

pub(super) const POSIX_SPAWN_START_SUSPENDED: i32 = 0x0080;
