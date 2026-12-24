use super::*;

#[test]
fn every_mode_round_trips_through_its_name() -> Result<(), LeaseTelemetryError> {
    for mode in [LeaseTelemetry::Off, LeaseTelemetry::Cgroup, LeaseTelemetry::Hardware] {
        assert_eq!(mode.to_string().parse::<LeaseTelemetry>()?, mode);
    }
    Ok(())
}

#[test]
fn an_unknown_name_is_refused_with_the_choices() {
    assert_eq!(
        "pmu".parse::<LeaseTelemetry>().err(),
        Some(LeaseTelemetryError("pmu".to_owned()))
    );
}

#[test]
fn hardware_counters_include_the_cgroup_signals() {
    assert!(!LeaseTelemetry::Off.reads_cgroups());
    assert!(LeaseTelemetry::Cgroup.reads_cgroups());
    assert!(!LeaseTelemetry::Cgroup.reads_hardware_counters());
    assert!(LeaseTelemetry::Hardware.reads_cgroups());
    assert!(LeaseTelemetry::Hardware.reads_hardware_counters());
}

#[test]
fn telemetry_is_off_unless_asked_for() {
    assert_eq!(LeaseTelemetry::default(), LeaseTelemetry::Off);
}
