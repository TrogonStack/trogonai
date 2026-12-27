use trogon_sandbox_contract::SandboxUserName;
use trogon_sandbox_protocol::resolve_exec_cwd;
use trogon_sandbox_wasmkernel_protocol::Who;

use crate::admitted_spec::AdmittedSpec;
use crate::files::FileError;
use crate::who::who_named;

/// A path as the caller gave it, and the absolute one it means in the guest.
#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct FilePath {
    given: String,
    absolute: String,
}

impl FilePath {
    /// `folder` is where a relative path starts.
    pub(crate) fn new(folder: &str, path: &str) -> Result<Self, FileError> {
        if path.is_empty() || path.contains('\0') {
            return Err(FileError::InvalidPath);
        }
        Ok(Self {
            given: path.to_owned(),
            absolute: resolve_exec_cwd(folder, Some(path)),
        })
    }

    pub(crate) fn given(&self) -> &str {
        &self.given
    }

    pub(crate) fn absolute(&self) -> &str {
        &self.absolute
    }

    /// The path when it is not a spelling of the root folder, which no operation may replace or remove.
    pub(crate) fn below_root(self) -> Result<Self, FileError> {
        let mut depth = 0_usize;
        for part in self.absolute.split('/') {
            match part {
                "" | "." => {}
                ".." => depth = depth.saturating_sub(1),
                _ => depth += 1,
            }
        }
        if depth == 0 { Err(FileError::Root) } else { Ok(self) }
    }

    /// The folder that holds it.
    pub(crate) fn folder(&self) -> &str {
        match self.absolute.trim_end_matches('/').rsplit_once('/') {
            Some((folder, _)) if !folder.is_empty() => folder,
            _ => "/",
        }
    }

    pub(crate) fn name(&self) -> &str {
        match self.absolute.trim_end_matches('/').rsplit_once('/') {
            Some((_, name)) if !name.is_empty() => name,
            _ => "/",
        }
    }
}

/// Whose files a request works on and where its relative paths start.
pub(crate) fn place<'a>(
    spec: &'a AdmittedSpec,
    as_user: Option<&SandboxUserName>,
) -> Result<(Who, &'a str), FileError> {
    let named = match as_user {
        Some(name) => Some(who_named(name.as_str()).ok_or(FileError::User)?),
        None => None,
    };
    Ok(spec.place(named))
}

#[cfg(test)]
mod tests;
