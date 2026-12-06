use crate::HostControlError;

/// Why a workload could not be confirmed gone.
#[derive(Debug, thiserror::Error)]
pub enum ReclaimError {
    /// The name is held by a workload this attempt does not own. It is left alone.
    #[error("workload {0} belongs to another attempt and was left alone")]
    Foreign(String),
    /// The host never confirmed the workload gone within the deadline.
    #[error("workload {name} was not confirmed deleted{}", .last.as_ref().map(|e| format!(": {e}")).unwrap_or_default())]
    Unconfirmed {
        name: String,
        last: Option<HostControlError>,
    },
}
