use std::num::NonZeroU64;

use trogonai_proto::session_contracts::trogonai::session::sessions::artifacts::v1alpha1::ReadArtifactRangeRequest;

use crate::{RangeError, Verification};

/// A validated range read: a first byte, a non-zero length and the caller's verification requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeRequest {
    offset: u64,
    length: NonZeroU64,
    verification: Verification,
}

impl RangeRequest {
    pub fn new(offset: u64, length: u64, verification: Verification) -> Result<Self, RangeError> {
        let length = NonZeroU64::new(length).ok_or(RangeError::ZeroLength)?;
        Ok(Self {
            offset,
            length,
            verification,
        })
    }

    pub fn from_wire(request: &ReadArtifactRangeRequest) -> Result<Self, RangeError> {
        Self::new(
            request.offset,
            request.length,
            Verification::from_wire(request.verification),
        )
    }

    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn length(&self) -> u64 {
        self.length.get()
    }

    pub fn verification(&self) -> Verification {
        self.verification
    }
}
