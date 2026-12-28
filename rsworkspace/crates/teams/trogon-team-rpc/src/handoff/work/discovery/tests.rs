use trogon_team_service::TeamServiceError as Error;

use super::page::{PageMode, parse_page, select_page};
use super::worker_match::parse;
use trogonai_proto::teams::WorkerMatch;

#[test]
fn rejects_after_without_page_size_and_invalid_bounds() {
    assert!(matches!(
        parse_page(None, Some("task-a".into())),
        Err(Error::InvalidInput)
    ));
    assert!(matches!(parse_page(Some(0), None), Err(Error::InvalidInput)));
    assert!(matches!(parse_page(Some(129), None), Err(Error::InvalidInput)));
    assert!(matches!(
        parse_page(Some(1), Some(" ".into())),
        Err(Error::InvalidInput)
    ));
    assert!(matches!(
        parse_page(Some(1), Some("a\nb".into())),
        Err(Error::InvalidInput)
    ));
}

#[test]
fn bounded_pages_only_continue_at_an_eligible_id() -> Result<(), Error> {
    let ids = (0..129).map(|n| format!("task-{n:03}")).collect::<Vec<_>>();
    assert!(matches!(
        select_page(&ids, PageMode::Legacy, String::as_str),
        Err(Error::HistoryLimit)
    ));
    let visible = ["a", "c", "e"];
    let first = select_page(&visible, parse_page(Some(2), None)?, |id| *id)?;
    assert_eq!(first.views, &["a", "c"]);
    assert_eq!(first.next_after_task_id.as_deref(), Some("c"));
    let last = select_page(&visible, parse_page(Some(2), first.next_after_task_id)?, |id| *id)?;
    assert_eq!(last.views, &["e"]);
    assert!(last.next_after_task_id.is_none());
    let gap = select_page(&visible, parse_page(Some(1), Some("b".into()))?, |id| *id)?;
    assert_eq!(gap.views, &["c"]);
    assert_eq!(gap.next_after_task_id.as_deref(), Some("c"));
    let end = select_page(&visible, parse_page(Some(1), Some("e".into()))?, |id| *id)?;
    assert!(end.views.is_empty());
    assert!(end.next_after_task_id.is_none());
    Ok(())
}

#[test]
fn worker_match_requires_opaque_role_positive_budget_and_explicit_flag() {
    let valid = WorkerMatch {
        role_id: Some("builder".into()),
        maximum_budget: Some(3),
        private_ready: Some(false),
    };
    assert!(parse(&valid).is_ok());
    for role_id in [None, Some(""), Some(" "), Some("role\nid")] {
        let invalid = WorkerMatch {
            role_id: role_id.map(str::to_owned),
            ..valid.clone()
        };
        assert!(matches!(parse(&invalid), Err(Error::InvalidInput)));
    }
    for maximum_budget in [None, Some(0)] {
        let invalid = WorkerMatch {
            maximum_budget,
            ..valid.clone()
        };
        assert!(matches!(parse(&invalid), Err(Error::InvalidInput)));
    }
    let invalid = WorkerMatch {
        private_ready: None,
        ..valid
    };
    assert!(matches!(parse(&invalid), Err(Error::InvalidInput)));
}
