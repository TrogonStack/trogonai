use std::num::NonZeroU8;

use crate::constants::MAX_LEASES_LIMIT;
use crate::instabox_config_error::InstaboxConfigError;

#[derive(Debug, Clone, Copy)]
pub(crate) struct MaxLeases(NonZeroU8);

impl MaxLeases {
    pub(crate) fn new(value: usize) -> Result<Self, InstaboxConfigError> {
        u8::try_from(value)
            .ok()
            .and_then(NonZeroU8::new)
            .filter(|value| value.get() <= MAX_LEASES_LIMIT)
            .map(Self)
            .ok_or(InstaboxConfigError::MaxLeases(value))
    }

    pub(crate) fn get(self) -> u8 {
        self.0.get()
    }
}
