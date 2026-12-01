use std::path::PathBuf;
use std::time::Duration;

use crate::Agent37Template;

/// The unchecked settings a [`crate::Agent37Config`] is parsed from.
#[derive(Debug, Clone)]
pub struct Agent37ConfigParts {
    pub template: Agent37Template,
    pub state_dir: PathBuf,
    pub boot_timeout: Duration,
    pub max_leases: usize,
}
