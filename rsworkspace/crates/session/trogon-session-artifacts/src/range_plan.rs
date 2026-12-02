use trogonai_proto::session_contracts::trogonai::session::sessions::artifacts::v1alpha1::RangeVerifiability;

use crate::{ChunkSize, RangeCap, RangeError, RangeRequest, Verification};

/// The bytes a range read serves, `start..end`, and what the caller can check about them.
///
/// The served range differs from the requested one in three ways, all reported on the response
/// rather than hidden. It ends early at the end of the artifact. When verification is required it
/// widens to whole chunks, so the served offset can be below the requested one. And it stops at
/// the last whole chunk that fits under the server's cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangePlan {
    start: u64,
    end: u64,
    verifiability: RangeVerifiability,
}

impl RangePlan {
    /// Plans a read of an available artifact of `size_bytes`, whose chunk size is known only if it
    /// was recorded with a chunk manifest.
    pub fn new(
        request: &RangeRequest,
        size_bytes: u64,
        chunk_size: Option<ChunkSize>,
        cap: RangeCap,
    ) -> Result<Self, RangeError> {
        let offset = request.offset();
        if offset >= size_bytes {
            return Err(RangeError::PastEnd { offset, size_bytes });
        }
        if request.length() > cap.get() {
            return Err(RangeError::TooLarge {
                requested: request.length(),
                max: cap.get(),
            });
        }
        let requested_end = offset.saturating_add(request.length()).min(size_bytes);
        let (start, end, verifiability) = match (chunk_size, request.verification()) {
            (None, Verification::Required) => return Err(RangeError::VerificationUnavailable),
            (None, Verification::NotRequired) => (
                offset,
                requested_end,
                RangeVerifiability::RANGE_VERIFIABILITY_NO_MANIFEST,
            ),
            (Some(chunk), Verification::Required) => {
                let chunk_bytes = chunk.get();
                let whole_chunks = cap.get() / chunk_bytes;
                if whole_chunks == 0 {
                    return Err(RangeError::ChunkExceedsCap {
                        chunk_size: chunk_bytes,
                        max: cap.get(),
                    });
                }
                let start = chunk.floor(offset);
                // The chunk holding the last requested byte ends at the next boundary, or at the
                // end of the artifact for the last chunk.
                let last = requested_end - 1;
                let aligned_end = chunk.floor(last).saturating_add(chunk_bytes).min(size_bytes);
                let capped_end = start.saturating_add(whole_chunks * chunk_bytes);
                (
                    start,
                    aligned_end.min(capped_end),
                    RangeVerifiability::RANGE_VERIFIABILITY_VERIFIABLE,
                )
            }
            (Some(chunk), Verification::NotRequired) => {
                let verifiability = if chunk.aligns(offset, requested_end, size_bytes) {
                    RangeVerifiability::RANGE_VERIFIABILITY_VERIFIABLE
                } else {
                    RangeVerifiability::RANGE_VERIFIABILITY_RANGE_NOT_ALIGNED
                };
                (offset, requested_end, verifiability)
            }
        };
        Ok(Self {
            start,
            end,
            verifiability,
        })
    }

    /// First byte served, which goes on the response as its offset.
    pub fn start(&self) -> u64 {
        self.start
    }

    /// One past the last byte served.
    pub fn end(&self) -> u64 {
        self.end
    }

    #[expect(clippy::len_without_is_empty, reason = "a plan always serves at least one byte")]
    pub fn len(&self) -> u64 {
        self.end - self.start
    }

    pub fn verifiability(&self) -> RangeVerifiability {
        self.verifiability
    }
}
