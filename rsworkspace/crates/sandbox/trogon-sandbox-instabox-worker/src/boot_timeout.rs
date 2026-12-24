use std::time::Duration;

use crate::instabox_config_error::InstaboxConfigError;

#[derive(Debug, Clone, Copy)]
pub(crate) struct BootTimeout(Duration);

impl BootTimeout {
    pub(crate) fn new(value: Duration) -> Result<Self, InstaboxConfigError> {
        if value.is_zero() {
            return Err(InstaboxConfigError::BootTimeout);
        }
        Ok(Self(value))
    }

    pub(crate) fn get(self) -> Duration {
        self.0
    }
}
