use trogon_scheduler_domain::LifecycleError;

use super::*;

#[test]
fn invalid_persisted_lifecycle_is_an_internal_fault_for_every_command() {
    for error in [
        LifecycleError::Missing,
        LifecycleError::Unknown(0),
        LifecycleError::Unknown(-7),
    ] {
        let expected = status::faulted(FaultClass::Internal, &error);
        assert_eq!(CreateScheduleDecideError::from(error).status(), expected);
        assert_eq!(PauseScheduleError::from(error).status(), expected);
        assert_eq!(ResumeScheduleError::from(error).status(), expected);
        assert_eq!(RemoveScheduleError::from(error).status(), expected);
    }
}
