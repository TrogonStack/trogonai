//! Who this machine says is running trogonai.
//!
//! A terminal session's private authority is held under a name, and on a machine with users
//! that name is the user. It never leaves the machine, so it is the smallest thing that
//! distinguishes one person's sessions from another's on the same disk.

/// The name this machine's private terminal authority is held under.
#[must_use]
pub fn profile_user() -> Option<String> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        Some(format!("uid-{}", rustix::process::getuid().as_raw()))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

#[cfg(test)]
mod tests;
