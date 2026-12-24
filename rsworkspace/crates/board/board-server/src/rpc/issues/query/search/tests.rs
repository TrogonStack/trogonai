use super::*;
#[test]
fn groups_and_literal_labels_follow_boolean_precedence() {
    let issue = Issue {
        silent_mentions: Default::default(),
        attachments: Vec::new(),
        attachment_origin: None,
        pinned: false,
        reopened_at_ms: None,
        id: "iss_00000000000000000000000001".into(),
        thread_id: "thr_00000000000000000000000001".into(),
        number: 1,
        revision: 1,
        author: "ada".into(),
        created_at_ms: 1,
        updated_at_ms: 1,
        data: NewIssue {
            tenant: Default::default(),
            channel: "dev".parse().unwrap(),
            title: "slow build".into(),
            body: String::new(),
            status: IssueStatus::Todo,
            labels: ["bug".into(), "has,comma".into()].into(),
            assignees: Default::default(),
            milestone: None,
            issue_type: None,
            fields: Default::default(),
        },
        workflow_step_id: None,
        started_at_ms: None,
    };
    for q in [
        "(label:bug AND \"slow build\") OR is:closed",
        "is:issue label:other,bug -label:wip",
        "label:\"has,comma\"",
    ] {
        assert!(Query::parse(q).unwrap().0.matches(&issue), "{q}");
    }
    for q in ["label:other OR label:bug is:closed", "-label:other,bug"] {
        assert!(!Query::parse(q).unwrap().0.matches(&issue), "{q}");
    }
    for q in [
        "AND label:a",
        "is:open OR",
        "(label:a",
        "a )",
        "((((((a))))))",
        "a AND OR b",
    ] {
        assert!(Query::parse(q).is_err(), "{q}");
    }
}
