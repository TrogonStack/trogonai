use std::time::Duration;

/// How long a nonblocking write waits before trying again on a full pipe.
///
/// This is a translation choice, not a claim that the two wait the same way.
pub(super) const NONBLOCKING_WRITE_RETRY: Duration = Duration::from_millis(1);

/// The permissions a terminal launcher's own private files are created with.
///
/// Its only two call sites, the launcher's private file and its control socket, both belong to the launcher subcommand's own `main`, which is the launcher's future entry point rather than anything this crate builds; the value is named here ahead of that so the launcher does not have to rediscover it. Distinct from `private_file::PRIVATE_FILE_MODE`, which happens to share the same number for a different file, at a different call site, in this crate.
pub const PRIVATE_FILE_MODE: u32 = 0o600;

/// `ioctl(fd, TIOCSCTTY, 0)`'s request code, per platform.
///
/// `forbid(unsafe_code)` rules out issuing a raw `ioctl` from this crate at all; the operation itself is reached through the safe `rustix::process::ioctl_tiocsctty` instead.
#[cfg(target_os = "macos")]
pub const IOCTL_SET_CONTROLLING_TERMINAL: i32 = 0x2000_7461;

/// `ioctl(fd, TIOCSCTTY, 0)`'s request code, per platform. See
/// [`IOCTL_SET_CONTROLLING_TERMINAL`] on macOS for why this is a bare number.
#[cfg(all(target_os = "linux", not(target_os = "macos")))]
pub const IOCTL_SET_CONTROLLING_TERMINAL: i32 = 0x540E;

/// `ioctl(fd, TIOCSCTTY, 0)`'s request code, per platform.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const IOCTL_SET_CONTROLLING_TERMINAL: i32 = 0;

/// `ioctl(fd, TIOCSWINSZ, ...)`'s request code, per platform.
///
/// As with [`IOCTL_SET_CONTROLLING_TERMINAL`], this crate reaches the operation through the safe `rustix::termios::tcsetwinsize` in [`resize_fd`] rather than issuing the `ioctl` by number; the constant is kept for the same reason.
#[cfg(target_os = "macos")]
pub const IOCTL_SET_WINDOW_SIZE: i32 = 0x8008_7467_u32 as i32;

/// `ioctl(fd, TIOCSWINSZ, ...)`'s request code, per platform.
#[cfg(all(target_os = "linux", not(target_os = "macos")))]
pub const IOCTL_SET_WINDOW_SIZE: i32 = 0x5414;

/// `ioctl(fd, TIOCSWINSZ, ...)`'s request code, per platform.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const IOCTL_SET_WINDOW_SIZE: i32 = 0;
