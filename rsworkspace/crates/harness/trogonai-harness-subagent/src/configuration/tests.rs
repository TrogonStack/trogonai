use super::*;

#[test]
fn a_child_nobody_configured_runs_without_stopping_to_ask() {
    let configuration = Configuration::new(SubagentName::new("reviewer").expect("a name is a name"));
    assert_eq!(configuration.permission_mode, PermissionMode::Yolo);
    assert_eq!(configuration.model, None);
    assert_eq!(configuration.effort, None);
    assert_eq!(configuration.access, ChildAccess::Full);
}

#[test]
fn any_read_only_say_makes_the_whole_chain_read_only() {
    assert_eq!(ChildAccess::Full.narrowest(ChildAccess::Full), ChildAccess::Full);
    assert_eq!(
        ChildAccess::Full.narrowest(ChildAccess::ReadOnly),
        ChildAccess::ReadOnly
    );
    assert_eq!(
        ChildAccess::ReadOnly.narrowest(ChildAccess::Full),
        ChildAccess::ReadOnly
    );
}

#[test]
fn an_access_reads_back_from_its_own_spelling_and_nothing_else() {
    for access in ChildAccess::ALL {
        assert_eq!(ChildAccess::parse(access.label()), Some(access));
    }
    assert_eq!(ChildAccess::parse("write"), None);
    assert_eq!(ChildAccess::parse("READ_ONLY"), None);
}
