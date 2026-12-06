/// Why a lease's run could not be retired.
#[derive(Debug, thiserror::Error)]
pub enum RetireError {
    /// The task that runs the lease ended without confirming it finished.
    #[error("the lease task ended without a completion receipt")]
    NoReceipt,
}
