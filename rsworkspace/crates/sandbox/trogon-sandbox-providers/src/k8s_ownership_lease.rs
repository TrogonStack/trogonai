use crate::K8sResourceReceipt;

/// A lease the cluster confirmed this worker still holds, with every object that belongs to it.
pub struct ConfirmedK8sLease {
    pub awaiting_uid_record: bool,
    pub allocation: Option<String>,
    pub tenant: Option<String>,
    pub lease_id: String,
    pub owner: K8sResourceReceipt,
    pub pod: Option<K8sResourceReceipt>,
    pub resources: Vec<K8sResourceReceipt>,
    pub expired: bool,
    /// Job revision observed with both the worker's preparation annotation and suspension.
    pub preparing_revision: Option<String>,
}
