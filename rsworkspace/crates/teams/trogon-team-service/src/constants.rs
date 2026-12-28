use std::num::NonZeroU64;

pub(crate) const HISTORY_LIMIT: NonZeroU64 = NonZeroU64::MIN.saturating_add(16_383);
