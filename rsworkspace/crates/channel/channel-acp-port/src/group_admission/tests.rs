use super::GroupAdmission;

#[test]
fn a_policy_is_named_and_anything_else_refused() {
    assert_eq!("linked-sender".parse(), Ok(GroupAdmission::LinkedSender));
    assert_eq!("manual".parse(), Ok(GroupAdmission::Manual));
    assert!("anyone".parse::<GroupAdmission>().is_err());
    assert_eq!(
        GroupAdmission::default(),
        GroupAdmission::Manual,
        "opening rooms is opted into"
    );
}
