use super::{ScheduleError, cancellation_id, wire_id};

#[test]
fn cancellation_resolves_only_one_unambiguous_native_schedule() {
    let current = "sch_01jd0000000000000000000001";
    let legacy = "sch-01jd0000000000000000000001";
    assert_eq!(wire_id(legacy), current);
    assert_eq!(wire_id(current), current);
    let missing = || Err(ScheduleError::Missing.into());
    assert_eq!(
        cancellation_id(Ok(current.into()), missing()).ok().as_deref(),
        Some(current)
    );
    assert_eq!(
        cancellation_id(missing(), Ok(legacy.into())).ok().as_deref(),
        Some(legacy)
    );
    assert!(cancellation_id(Ok(current.into()), Ok(legacy.into())).is_err());
    assert!(cancellation_id(missing(), missing()).is_err());
    assert!(cancellation_id(Err(ScheduleError::InFlight.into()), Ok(legacy.into())).is_err());
}
