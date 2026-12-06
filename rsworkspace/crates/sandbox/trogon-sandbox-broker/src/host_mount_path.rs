#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) struct HostMountPath<'a>(&'a str);

#[derive(Debug, thiserror::Error)]
#[error("host_mount path must be a normalized absolute POSIX path without NUL bytes")]
pub(crate) struct HostMountPathError;

impl<'a> HostMountPath<'a> {
    pub(crate) fn new(path: &'a str) -> Result<Self, HostMountPathError> {
        let body = path.strip_prefix('/').ok_or(HostMountPathError)?;
        if body.contains('\0') || (!body.is_empty() && body.split('/').any(|part| matches!(part, "" | "." | ".."))) {
            return Err(HostMountPathError);
        }
        Ok(Self(path))
    }

    pub(crate) fn contains(self, path: HostMountPath<'_>) -> bool {
        self.0 == path.0
            || path
                .0
                .strip_prefix(self.0)
                .is_some_and(|suffix| suffix.starts_with('/'))
    }
}
