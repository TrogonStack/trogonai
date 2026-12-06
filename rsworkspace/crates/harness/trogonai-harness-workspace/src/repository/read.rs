//! Bounded acquisition of repository metadata under one operation ledger.

use std::path::{Path, PathBuf};

use trogonai_harness_host::{CancelToken, FileReadLimit, FileSystem, FsError, Metadata};

use crate::discovery_budget::RepositoryBudget;
use crate::discovery_budget::{DiscoveryBudget, DiscoveryCoverage, DiscoveryGap};
use crate::discovery_error::DiscoveryError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FinalLink {
    Follow,
    Refuse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Bounded {
    Content(Vec<u8>),
    Missing,
    Unavailable,
}

pub(crate) struct ReadContext<'a> {
    files: &'a dyn FileSystem,
    pub(crate) budget: &'a mut RepositoryBudget,
    coverage: &'a mut DiscoveryCoverage,
    pub(crate) cancel: &'a CancelToken,
}

impl<'a> ReadContext<'a> {
    pub(crate) fn new(
        files: &'a dyn FileSystem,
        budget: &'a mut DiscoveryBudget,
        coverage: &'a mut DiscoveryCoverage,
        cancel: &'a CancelToken,
    ) -> Self {
        Self {
            files,
            budget: &mut budget.repository,
            coverage,
            cancel,
        }
    }

    pub(crate) fn check(&self) -> Result<(), DiscoveryError> {
        if self.cancel.is_cancelled() {
            Err(DiscoveryError::Cancelled)
        } else {
            Ok(())
        }
    }

    pub(crate) fn unavailable(&mut self) {
        self.coverage.record(DiscoveryGap::RepositoryMetadataUnavailable);
    }

    pub(crate) fn path(&self, bytes: usize) -> Result<(), DiscoveryError> {
        if bytes > crate::MAX_PATH_BYTES {
            return Err(crate::discovery_budget::RepositoryLimitError::PathBytes.into());
        }
        Ok(())
    }

    pub(crate) async fn metadata(&mut self, path: &Path) -> Result<Option<Metadata>, DiscoveryError> {
        self.check()?;
        self.path(path.as_os_str().len())?;
        self.budget.file()?;
        let result = self.files.metadata(path).await;
        self.check()?;
        match result {
            Ok(metadata) => Ok(Some(metadata)),
            Err(FsError::NotFound(_)) => Ok(None),
            Err(FsError::Unsupported) => Err(DiscoveryError::Fs(FsError::Unsupported)),
            Err(_) => {
                self.unavailable();
                Ok(None)
            }
        }
    }

    pub(crate) async fn canonicalize(&mut self, path: &Path) -> Result<Option<PathBuf>, DiscoveryError> {
        self.check()?;
        self.path(path.as_os_str().len())?;
        self.budget.file()?;
        let result = self.files.canonicalize(path).await;
        self.check()?;
        match result {
            Ok(path) => {
                self.path(path.as_os_str().len())?;
                Ok(Some(path))
            }
            Err(FsError::NotFound(_)) => Ok(None),
            Err(FsError::Unsupported) => Err(DiscoveryError::Fs(FsError::Unsupported)),
            Err(_) => {
                self.unavailable();
                Ok(None)
            }
        }
    }

    pub(crate) async fn read(
        &mut self,
        path: &Path,
        max_bytes: u64,
        link: FinalLink,
    ) -> Result<Bounded, DiscoveryError> {
        self.check()?;
        self.path(path.as_os_str().len())?;
        self.budget.file()?;
        if link == FinalLink::Refuse {
            let result = self.files.read_link(path).await;
            self.check()?;
            match result {
                Ok(Some(_)) => {
                    self.unavailable();
                    return Ok(Bounded::Unavailable);
                }
                Err(FsError::NotFound(_)) => return Ok(Bounded::Missing),
                Err(FsError::Unsupported) => return Err(DiscoveryError::Fs(FsError::Unsupported)),
                Err(_) => {
                    self.unavailable();
                    return Ok(Bounded::Unavailable);
                }
                Ok(None) => {}
            }
        }
        let result = self.files.metadata(path).await;
        self.check()?;
        let metadata = match result {
            Ok(metadata) => metadata,
            Err(FsError::NotFound(_)) => return Ok(Bounded::Missing),
            Err(FsError::Unsupported) => return Err(DiscoveryError::Fs(FsError::Unsupported)),
            Err(_) => {
                self.unavailable();
                return Ok(Bounded::Unavailable);
            }
        };
        if !metadata.is_file || metadata.len > max_bytes {
            self.unavailable();
            return Ok(Bounded::Unavailable);
        }
        let requested = metadata
            .len
            .checked_add(1)
            .ok_or(crate::discovery_budget::RepositoryLimitError::MetadataBytes)?;
        let limit =
            usize::try_from(requested).map_err(|_| crate::discovery_budget::RepositoryLimitError::MetadataBytes)?;
        self.budget.reserve_bytes(requested)?;
        let result = self.files.read_prefix_bounded(path, FileReadLimit::new(limit)).await;
        self.check()?;
        match result {
            Ok(content) => {
                if content.len() > limit {
                    return Err(DiscoveryError::Fs(FsError::Other {
                        path: path.to_path_buf(),
                        message: "the host exceeded the metadata acquisition limit".into(),
                    }));
                }
                self.budget.refund_bytes(requested - content.len() as u64);
                if content.len() as u64 == metadata.len {
                    Ok(Bounded::Content(content))
                } else {
                    self.unavailable();
                    Ok(Bounded::Unavailable)
                }
            }
            Err(FsError::Unsupported) => Err(DiscoveryError::Fs(FsError::Unsupported)),
            Err(FsError::NotFound(_)) => Ok(Bounded::Missing),
            Err(_) => {
                self.unavailable();
                Ok(Bounded::Unavailable)
            }
        }
    }
}

#[cfg(test)]
mod tests;
