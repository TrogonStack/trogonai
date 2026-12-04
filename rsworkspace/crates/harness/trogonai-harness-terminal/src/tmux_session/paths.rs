//! Where a tmux backend keeps its artifacts.

/// A backend identity is not the shape `validBackendIdentity` requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("that is not a tmux backend identity")]
pub struct InvalidTmuxBackendIdentityError;

/// The name [`InvalidTmuxBackendIdentityError`] had before every error type ended in `Error`.
pub type InvalidTmuxBackendIdentity = InvalidTmuxBackendIdentityError;

/// The filesystem paths one tmux backend's artifacts live at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// The control socket the launcher and tmux itself listen on.
    pub socket: String,
    /// Where the launcher's [`super::LauncherConfig`] is written.
    pub config: String,
    /// Where the launcher appends [`super::LifecycleFrame`]s.
    pub lifecycle: String,
    /// Where the launcher writes the shell's identity once it starts.
    pub shell_identity: String,
    /// Where the backend's manifest is written.
    pub manifest: String,
    /// A marker file whose existence means the manifest is safe to read.
    pub manifest_ready: String,
    /// A marker file whose existence releases the launcher to start the shell.
    pub release: String,
    /// A marker file whose existence releases the launcher to run a command.
    pub command_release: String,
    /// Where the shell's bootstrap script is written.
    pub bootstrap: String,
    /// Where a queued command's text is written.
    pub command: String,
    /// The socket the marker protocol authenticates a launched shell over.
    pub marker_socket: String,
    /// The socket a screen capture request connects to.
    pub capture_socket: String,
    /// The tmux session name this backend owns.
    pub session_name: String,
    /// The tmux target (session and pane) this backend addresses.
    pub target: String,
}

impl Paths {
    /// The paths for the backend named `backend_identity`, rooted at
    /// `durable_root` for artifacts that must survive a reboot and
    /// `transport_root` for the tmux control socket.
    pub fn init(
        durable_root: &str,
        transport_root: &str,
        backend_identity: &str,
    ) -> Result<Self, InvalidTmuxBackendIdentityError> {
        if !valid_backend_identity(backend_identity) {
            return Err(InvalidTmuxBackendIdentityError);
        }
        Ok(Self {
            socket: format!("{transport_root}/tmux.sock"),
            config: artifact_path(durable_root, backend_identity, "config.json"),
            lifecycle: artifact_path(durable_root, backend_identity, "lifecycle.bin"),
            shell_identity: artifact_path(durable_root, backend_identity, "shell-identity.json"),
            manifest: artifact_path(durable_root, backend_identity, "manifest.json"),
            manifest_ready: artifact_path(durable_root, backend_identity, "manifest-ready"),
            release: artifact_path(durable_root, backend_identity, "release"),
            command_release: artifact_path(durable_root, backend_identity, "command-release"),
            bootstrap: artifact_path(durable_root, backend_identity, "bootstrap"),
            command: artifact_path(durable_root, backend_identity, "command"),
            marker_socket: format!("/tmp/trogonai-tmux-marker-{backend_identity}.sock"),
            capture_socket: format!("/tmp/trogonai-tmux-capture-{backend_identity}.sock"),
            session_name: format!("trogonai-{backend_identity}"),
            target: format!("trogonai-{backend_identity}:terminal.0"),
        })
    }
}

/// One artifact's path: `{root}/tmux-{identity}-{suffix}`.
fn artifact_path(root: &str, identity: &str, suffix: &str) -> String {
    format!("{root}/tmux-{identity}-{suffix}")
}

/// A backend identity is exactly 32 lowercase hex digits.
pub(crate) fn valid_backend_identity(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests;
