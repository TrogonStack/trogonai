use super::*;

pub(super) const EMPTY_INVALIDATION_RANGE: FrameInvalidationRange = FrameInvalidationRange {
    reason: FrameInvalidationReason::ReservedGapClear,
    top: 0,
    bottom: 0,
};

/// Maximum number of separately tracked invalidation ranges.
pub const MAX_FRAME_INVALIDATION_RANGES: usize = 8;
