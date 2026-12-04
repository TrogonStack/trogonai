use super::*;

#[test]
fn inbound_subjects_are_non_empty_and_distinct() {
    let subjects = [
        SLACK_INBOUND,
        SLACK_INBOUND_REACTION,
        SLACK_INBOUND_MESSAGE_CHANGED,
        SLACK_INBOUND_MESSAGE_DELETED,
        SLACK_INBOUND_THREAD_BROADCAST,
        SLACK_INBOUND_MEMBER,
        SLACK_INBOUND_CHANNEL,
        SLACK_INBOUND_SLASH_COMMAND,
        SLACK_INBOUND_BLOCK_ACTION,
        SLACK_INBOUND_APP_HOME,
        SLACK_INBOUND_VIEW_SUBMISSION,
        SLACK_INBOUND_VIEW_CLOSED,
        SLACK_INBOUND_PIN,
        SLACK_INBOUND_LINK_SHARED,
    ];
    for s in subjects {
        assert!(!s.is_empty());
    }
    let mut seen = std::collections::HashSet::new();
    for s in subjects {
        assert!(seen.insert(s), "duplicate subject: {s}");
    }
}

#[test]
fn outbound_subjects_are_distinct() {
    let subjects = [
        SLACK_OUTBOUND,
        SLACK_OUTBOUND_STREAM_START,
        SLACK_OUTBOUND_STREAM_APPEND,
        SLACK_OUTBOUND_STREAM_STOP,
        SLACK_OUTBOUND_REACTION,
        SLACK_OUTBOUND_VIEW_OPEN,
        SLACK_OUTBOUND_VIEW_PUBLISH,
        SLACK_OUTBOUND_SET_STATUS,
        SLACK_OUTBOUND_DELETE,
        SLACK_OUTBOUND_UPDATE,
        SLACK_OUTBOUND_READ_MESSAGES,
        SLACK_OUTBOUND_UPLOAD,
        SLACK_OUTBOUND_READ_REPLIES,
        SLACK_OUTBOUND_SET_SUGGESTED_PROMPTS,
        SLACK_OUTBOUND_PROACTIVE,
        SLACK_OUTBOUND_EPHEMERAL,
        SLACK_OUTBOUND_DELETE_FILE,
        SLACK_OUTBOUND_LIST_USERS,
        SLACK_OUTBOUND_LIST_CONVERSATIONS,
        SLACK_OUTBOUND_UNFURL,
        SLACK_OUTBOUND_GET_USER,
        SLACK_OUTBOUND_GET_EMOJI,
        SLACK_OUTBOUND_RESPONSE_URL,
    ];
    let mut seen = std::collections::HashSet::new();
    for s in subjects {
        assert!(seen.insert(s), "duplicate subject: {s}");
    }
}

#[test]
fn for_account_none_returns_bare() {
    assert_eq!(for_account(SLACK_INBOUND, None), SLACK_INBOUND);
}

#[test]
fn for_account_empty_returns_bare() {
    assert_eq!(for_account(SLACK_INBOUND, Some("")), SLACK_INBOUND);
}

#[test]
fn for_account_inserts_account_id() {
    assert_eq!(
        for_account("slack.inbound.message", Some("ws1")),
        "slack.ws1.inbound.message"
    );
}

#[test]
fn for_account_outbound_prefixed() {
    assert_eq!(for_account(SLACK_OUTBOUND, Some("acme")), "slack.acme.outbound.message");
}

#[test]
fn for_account_non_slack_subject_unchanged() {
    assert_eq!(for_account("other.subject", Some("ws1")), "other.subject");
}
