use std::collections::HashMap;
use std::sync::{Arc, Weak};

use trogon_sandbox_contract::LeaseAttemptIdentity;

use crate::{HostIncarnation, active_lease::ActiveLease};

#[derive(Default)]
pub(crate) struct AdmissionState {
    pub(crate) closed: bool,
    pub(crate) active: HashMap<LeaseAttemptIdentity, Arc<ActiveLease>>,
    pub(crate) maintenance: HashMap<String, Weak<()>>,
    pub(crate) reservations: HashMap<LeaseAttemptIdentity, Weak<()>>,
    pub(crate) runaways: HashMap<LeaseAttemptIdentity, HostIncarnation>,
}
