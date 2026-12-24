use std::time::Duration;

pub const SEALING_PURPOSE: &str = "sealing";

pub const SEALING_RESOURCE_TYPE: &str = "trogon.sealing/series";

pub(super) const DEK_LABEL: &str = "trogon/sealing/dek/v1";

pub(super) const KEY_LEN: usize = 32;

pub(super) const SEALING_LEASE_LIFETIME: Duration = Duration::from_secs(60);
