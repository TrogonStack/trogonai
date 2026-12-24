use super::TurnLimit;

#[test]
fn a_limit_is_a_positive_count() {
    assert_eq!("4".parse::<TurnLimit>().expect("limit").get(), 4);
    assert!("0".parse::<TurnLimit>().is_err(), "no turns at all is not a limit");
    assert!("many".parse::<TurnLimit>().is_err());
    assert_eq!(TurnLimit::default().get(), 16, "enough for a team's chats side by side");
}
