use std::collections::BTreeMap;

use trogon_sandbox_contract::EnvVarName;
use trogon_sandbox_wasmkernel_protocol::Who;

use crate::who::home_of;
use crate::working_dir::WorkingDir;

/// What a lease asked for its commands and files, with everything the worker cannot honour already refused.
#[derive(Clone)]
pub(crate) struct AdmittedSpec {
    /// The account of commands and file operations that name none.
    pub(crate) who: Who,
    pub(crate) working_dir: Option<WorkingDir>,
    pub(crate) env: BTreeMap<EnvVarName, String>,
}

impl AdmittedSpec {
    /// The account and the folder a request starts from. One that names an account starts in that account's home.
    pub(crate) fn place(&self, named: Option<Who>) -> (Who, &str) {
        match (named, &self.working_dir) {
            (Some(who), _) => (who, home_of(who)),
            (None, Some(dir)) => (self.who, dir.as_str()),
            (None, None) => (self.who, home_of(self.who)),
        }
    }
}
