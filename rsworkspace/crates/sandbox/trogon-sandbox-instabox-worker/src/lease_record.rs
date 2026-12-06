use std::collections::BTreeMap;

use crate::MachineId;

#[derive(Clone)]
pub(crate) struct LeaseRecord {
    pub(crate) machine: MachineId,
    pub(crate) cwd: String,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) public_urls: BTreeMap<u16, String>,
}
