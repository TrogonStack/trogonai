use std::collections::BTreeMap;
use std::num::NonZeroU32;

use trogon_sandbox_contract::OciImageRef;

/// The parts of a spec the worker acts on, after every unsupported field has been refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmittedSpec {
    pub(crate) image: OciImageRef,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) memory_mib: NonZeroU32,
    pub(crate) cpu_seconds: NonZeroU32,
}

impl AdmittedSpec {
    /// Where the guest component comes from.
    pub fn image(&self) -> &OciImageRef {
        &self.image
    }

    /// Environment handed to the guest.
    pub fn env(&self) -> &BTreeMap<String, String> {
        &self.env
    }

    /// The memory budget the guest's linear memories are capped to.
    pub fn memory_mib(&self) -> NonZeroU32 {
        self.memory_mib
    }

    /// The wall-clock budget of one run, in seconds.
    pub fn cpu_seconds(&self) -> NonZeroU32 {
        self.cpu_seconds
    }
}
