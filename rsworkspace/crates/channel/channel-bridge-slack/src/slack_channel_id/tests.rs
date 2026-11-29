use super::{SlackChannelId, SlackChannelIdError};

#[test]
fn a_slack_id_round_trips() {
    let id = SlackChannelId::new("D0123ABCD").expect("id");
    assert_eq!(id.as_str(), "D0123ABCD");
    assert_eq!(id.to_string(), "D0123ABCD");
}

#[test]
fn what_cannot_be_a_slack_id_is_refused() {
    assert_eq!(SlackChannelId::new(""), Err(SlackChannelIdError::Empty));
    assert_eq!(
        SlackChannelId::new("C01.23"),
        Err(SlackChannelIdError::InvalidCharacter('.'))
    );
    assert_eq!(
        SlackChannelId::new(&"C".repeat(SlackChannelId::MAX_LEN + 1)),
        Err(SlackChannelIdError::TooLong {
            max: SlackChannelId::MAX_LEN
        })
    );
}
