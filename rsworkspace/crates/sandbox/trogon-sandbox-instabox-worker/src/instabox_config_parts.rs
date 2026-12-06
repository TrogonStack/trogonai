use std::path::PathBuf;
use std::time::Duration;

use crate::InstaboxTemplate;

/// The unchecked settings a [`crate::InstaboxConfig`] is parsed from.
#[derive(Debug, Clone)]
pub struct InstaboxConfigParts {
    pub template: InstaboxTemplate,
    pub state_dir: PathBuf,
    pub boot_timeout: Duration,
    pub max_leases: usize,
}
