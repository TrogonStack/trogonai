use trogon_sandbox_wasmkernel_protocol::GuestPath;

/// An absolute folder in the guest.
#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct WorkingDir(String);

impl WorkingDir {
    pub(crate) fn new(path: &str) -> Option<Self> {
        (path.starts_with('/') && GuestPath::new(path).is_ok()).then(|| Self(path.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}
