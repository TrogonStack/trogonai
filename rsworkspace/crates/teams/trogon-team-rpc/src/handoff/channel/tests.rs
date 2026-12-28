use trogon_team_service::TeamServiceError as Error;

use super::page::{PageMode, parse_page, take_page};

#[test]
fn rejects_after_without_page_size_and_invalid_bounds() {
    assert!(matches!(
        parse_page("tenant", "project", "team", None, Some("channel-a".into())),
        Err(Error::InvalidInput)
    ));
    assert!(matches!(
        parse_page("tenant", "project", "team", Some(0), None),
        Err(Error::InvalidInput)
    ));
    assert!(matches!(
        parse_page("tenant", "project", "team", Some(129), None),
        Err(Error::InvalidInput)
    ));
    assert!(matches!(
        parse_page("tenant", "project", "team", Some(1), Some(" ".into())),
        Err(Error::InvalidInput)
    ));
    assert!(matches!(
        parse_page("tenant", "project", "team", Some(1), Some("a\nb".into())),
        Err(Error::InvalidInput)
    ));
}

#[test]
fn bounded_pages_continue_only_when_more_ids_remain() -> Result<(), Error> {
    assert!(matches!(
        parse_page("tenant", "project", "team", None, None)?,
        PageMode::Legacy
    ));
    let first = take_page(vec!["a".into(), "c".into(), "e".into()], 2);
    assert_eq!(first.channel_ids, ["a", "c"]);
    assert_eq!(first.next_after_channel_id.as_deref(), Some("c"));
    let last = take_page(vec!["e".into()], 2);
    assert_eq!(last.channel_ids, ["e"]);
    assert!(last.next_after_channel_id.is_none());
    let end = take_page(Vec::new(), 1);
    assert!(end.channel_ids.is_empty());
    assert!(end.next_after_channel_id.is_none());
    let exact = take_page(vec!["a".into(), "b".into()], 2);
    assert_eq!(exact.channel_ids, ["a", "b"]);
    assert!(exact.next_after_channel_id.is_none());
    Ok(())
}
