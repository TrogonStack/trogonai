use std::time::Duration;

use trogon_sandbox_contract::ProviderKind;

pub(crate) const PROVIDER: ProviderKind = ProviderKind::Virtax;
pub(crate) const CONTROL_TIMEOUT: Duration = Duration::from_secs(25);
pub(crate) const READY_TIMEOUT: Duration = Duration::from_secs(90);
pub(crate) const MAX_REPLY: u64 = 64 * 1024;
pub(crate) const MAX_FRAME: u64 = 1024 * 1024;
