use super::*;

#[test]
fn every_enabled_server_connects_when_the_phase_is_all() {
    assert_eq!(decide(true, true, None, Phase::All), Decision::Connect);
    assert_eq!(decide(true, false, None, Phase::All), Decision::Connect);
}

#[test]
fn ask_connects_required_servers_first_and_optional_ones_afterwards() {
    assert_eq!(decide(true, true, None, Phase::AskStartup), Decision::Connect);
    assert_eq!(decide(true, false, None, Phase::AskStartup), Decision::Deferred);
    assert_eq!(decide(true, true, None, Phase::AskDeferred), Decision::Deferred);
    assert_eq!(decide(true, false, None, Phase::AskDeferred), Decision::Connect);
    assert_eq!(decide(true, true, None, Phase::AcpStartup), Decision::Connect);
    assert_eq!(decide(true, false, None, Phase::AcpStartup), Decision::Connect);
}

#[test]
fn a_disabled_server_enters_no_connection_phase() {
    assert_eq!(decide(false, true, None, Phase::All), Decision::Disabled);
    assert_eq!(
        decide(false, true, Some(WorkspaceAdmission::Pending), Phase::AskStartup),
        Decision::Disabled
    );
    assert_eq!(
        decide(false, false, Some(WorkspaceAdmission::Approved), Phase::AskDeferred),
        Decision::Disabled
    );
    assert_eq!(
        decide(false, false, Some(WorkspaceAdmission::Rejected), Phase::AcpStartup),
        Decision::Disabled
    );
}

#[test]
fn workspace_admission_is_phase_derived_and_reject_is_absorbing() {
    let cases = [
        (
            WorkspaceAdmission::Approved,
            Decision::Connect,
            Decision::Connect,
            Decision::Deferred,
            Decision::Connect,
        ),
        (
            WorkspaceAdmission::Pending,
            Decision::Disabled,
            Decision::Disabled,
            Decision::Disabled,
            Decision::Disabled,
        ),
        (
            WorkspaceAdmission::Rejected,
            Decision::Disabled,
            Decision::Disabled,
            Decision::Disabled,
            Decision::Disabled,
        ),
    ];
    for (admission, all, ask_startup, ask_deferred, acp_startup) in cases {
        assert_eq!(decide(true, false, Some(admission), Phase::All), all);
        assert_eq!(decide(true, false, Some(admission), Phase::AskStartup), ask_startup);
        assert_eq!(decide(true, false, Some(admission), Phase::AskDeferred), ask_deferred);
        assert_eq!(decide(true, false, Some(admission), Phase::AcpStartup), acp_startup);
    }
}
