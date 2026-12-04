use super::GroupAdmission;
use trogon_channel::{ChannelAccount, SafeToken};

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

#[test]
fn only_a_linked_sender_policy_opens_a_chat_and_never_the_senders_own() {
    let account = ChannelAccount::new("telegram", "mybot").expect("valid account");
    let sender = account.endpoint_for(&SafeToken::from(42_i64));
    let room = account.endpoint_for(&SafeToken::from(-100_i64));

    assert!(GroupAdmission::LinkedSender.may_open(&room, &sender));
    assert!(!GroupAdmission::LinkedSender.may_open(&sender, &sender));
    assert!(!GroupAdmission::Manual.may_open(&room, &sender));
}
