use super::*;
#[test]
fn pagination_uses_issue_number_to_break_each_timestamp_tie() {
    let issues: Vec<_> = (1..=4)
        .map(|number| Issue {
            silent_mentions: Default::default(),
            attachments: Vec::new(),
            attachment_origin: None,
            pinned: false,
            reopened_at_ms: None,
            id: format!("iss_{number:026}"),
            thread_id: format!("thr_{number:026}"),
            number,
            revision: 1,
            author: "ada".into(),
            created_at_ms: 100,
            updated_at_ms: if number == 1 { 200 } else { 100 },
            data: NewIssue {
                tenant: Default::default(),
                channel: "dev".parse().unwrap(),
                title: "build".into(),
                body: String::new(),
                status: IssueStatus::Backlog,
                assignees: Default::default(),
                labels: Default::default(),
                issue_type: None,
                milestone: None,
                fields: Default::default(),
            },
            workflow_step_id: None,
            started_at_ms: None,
        })
        .collect();
    let mut across = IssueQuery {
        filter: Default::default(),
        query: "sort:created-asc".into(),
        size: 1,
        token: None,
    };
    let located = vec![
        ("board-b".to_owned(), issues[0].clone()),
        ("board-a".to_owned(), issues[0].clone()),
    ];
    let workflows = BTreeMap::from([
        ("board-a".to_owned(), Workflow::default()),
        ("board-b".to_owned(), Workflow::default()),
    ]);
    let first = across
        .select_located_with_workflows("", "ada", "discover", located.clone(), &workflows)
        .unwrap();
    assert_eq!(first.issues[0].0, "board-a");
    across.token = first.next;
    let second = across
        .select_located_with_workflows("", "ada", "discover", located, &workflows)
        .unwrap();
    assert_eq!(second.issues[0].0, "board-b");
    assert!(second.next.is_none());
    for (sort, expected) in [
        ("created-asc", [1, 2, 3, 4]),
        ("created-desc", [4, 3, 2, 1]),
        ("updated-asc", [2, 3, 4, 1]),
        ("updated-desc", [1, 4, 3, 2]),
    ] {
        let mut query = IssueQuery {
            query: format!("sort:{sort}"),
            filter: Default::default(),
            size: 1,
            token: None,
        };
        for n in expected {
            let result = query
                .select("repository", "ada", "search", issues.clone(), Workflow::default())
                .unwrap();
            assert_eq!(result.issues.len(), 1);
            assert_eq!(result.issues[0].1.number, n);
            query.token = result.next;
        }
        assert!(query.token.is_none());
    }
}
