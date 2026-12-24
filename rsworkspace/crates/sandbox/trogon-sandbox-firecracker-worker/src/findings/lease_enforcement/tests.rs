use super::*;

#[test]
fn every_mode_round_trips_through_its_name() -> Result<(), LeaseEnforcementError> {
    for mode in [LeaseEnforcement::Off, LeaseEnforcement::Observe] {
        assert_eq!(mode.to_string().parse::<LeaseEnforcement>()?, mode);
    }
    Ok(())
}

#[test]
fn modes_that_act_are_not_accepted_yet() {
    assert_eq!(
        "throttle".parse::<LeaseEnforcement>().err(),
        Some(LeaseEnforcementError("throttle".to_owned()))
    );
}

#[test]
fn findings_are_off_unless_asked_for() {
    assert_eq!(LeaseEnforcement::default(), LeaseEnforcement::Off);
    assert!(!LeaseEnforcement::Off.computes_findings());
    assert!(LeaseEnforcement::Observe.computes_findings());
}
