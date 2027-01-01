use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::capture::Capture;
use super::constants::MAX_CAPTURES;
use super::custody_error::SnapshotCustodyError;
use crate::daytona_api_snapshots::DaytonaProject;

/// Who owns the snapshots taken from one source sandbox, and whether the source may still take more.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CustodyRecord {
    version: u32,
    /// A digest of the Daytona API the source lives on.
    origin: String,
    pub(super) source: String,
    /// The project the source belongs to, or `None` for a fence written before the source could be read.
    pub(super) project: Option<DaytonaProject>,
    /// Set when the source is being cleaned up: no capture may start, and every unkept one is deleted.
    pub(super) closed: bool,
    pub(super) captures: BTreeMap<String, Capture>,
}

impl CustodyRecord {
    pub(super) fn new(origin: &str, source: &str, project: Option<DaytonaProject>, closed: bool) -> Self {
        Self {
            version: 2,
            origin: origin.to_owned(),
            source: source.to_owned(),
            project,
            closed,
            captures: BTreeMap::new(),
        }
    }

    pub(super) fn validate(&self, origin: &str, source: &str) -> Result<(), SnapshotCustodyError> {
        let project_known = self
            .project
            .as_ref()
            .is_some_and(|project| !project.id.is_empty() && !project.organization.is_empty());
        let fence_only = self.closed && self.captures.is_empty();
        if self.version != 2
            || self.origin != origin
            || self.source != source
            || self.source.is_empty()
            || !(project_known || (self.project.is_none() && fence_only))
            || self.captures.len() > MAX_CAPTURES
        {
            return Err(SnapshotCustodyError::InvalidIdentity);
        }
        for (name, capture) in &self.captures {
            validate_name(name)?;
            if capture.id().is_some_and(str::is_empty) {
                return Err(SnapshotCustodyError::InvalidState);
            }
        }
        Ok(())
    }
}

pub(super) fn validate_name(name: &str) -> Result<(), SnapshotCustodyError> {
    if crate::base::valid_image_name(name) {
        Ok(())
    } else {
        Err(SnapshotCustodyError::InvalidName)
    }
}
