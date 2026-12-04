pub(crate) mod constants;

use std::error::Error;

use crate::K8sResourceReceipt;

/// Persists the exact objects created or claimed during one targeted launch.
pub trait K8sReceiptRecorder: Send + Sync {
    fn allocation_id(&self) -> uuid::Uuid;
    /// Persists the intended suspended Job name before submitting the create.
    fn creating_job(&self, name: &str) -> Result<(), Box<dyn Error + Send + Sync>>;
    /// Persists the candidate UID before sending the revision-fenced warm claim.
    fn claiming(&self, pod: &K8sResourceReceipt) -> Result<(), Box<dyn Error + Send + Sync>>;
    fn record(&self, receipt: &K8sResourceReceipt) -> Result<(), Box<dyn Error + Send + Sync>>;
}
