use super::*;
use std::error::Error as _;

#[test]
fn cpu_stop_error_preserves_typed_reasons_and_original_messages() {
    for (reason, message) in [
        (CpuStopError::Exhausted, "guest CPU budget exhausted"),
        (CpuStopError::AccountingLost, "guest CPU accounting unavailable"),
    ] {
        let compatible: crate::CpuStop = reason;
        assert_eq!(compatible, reason);
        assert_eq!(reason.to_string(), message);
        assert!(reason.source().is_none());
        let error: anyhow::Error = reason.into();
        assert_eq!(error.downcast_ref::<crate::CpuStop>(), Some(&reason));
    }
}
