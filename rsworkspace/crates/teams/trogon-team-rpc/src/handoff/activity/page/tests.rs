use super::{ACTIVITY_LIMIT, Error, HandoffActivity, paginate};

fn handoff(index: usize) -> HandoffActivity {
    HandoffActivity {
        handoff_id: Some(format!("message-{index:03}")),
        timestamp_ms: Some(500),
        ..Default::default()
    }
}

#[test]
fn tied_timestamps_and_newer_arrivals_do_not_skip_or_duplicate_older_handoffs() -> Result<(), Error> {
    let mut history: Vec<_> = (0..=2 * ACTIVITY_LIMIT).map(handoff).collect();
    let mut first = history.clone();
    let before = paginate(&mut first, None, |row| row)?;
    assert_eq!(first.len(), ACTIVITY_LIMIT);
    assert_eq!(first[0], handoff(200));
    assert_eq!(before.as_deref(), Some("message-101"));

    let mut newer = handoff(999);
    newer.timestamp_ms = Some(501);
    history.push(newer);
    let mut second = history.clone();
    let before = paginate(&mut second, before.as_deref(), |row| row)?;
    assert_eq!(second.len(), ACTIVITY_LIMIT);
    assert_eq!(before.as_deref(), Some("message-001"));
    let mut last = history;
    assert_eq!(paginate(&mut last, before.as_deref(), |row| row)?, None);
    assert_eq!(last, [handoff(0)]);
    first.extend(second);
    first.extend(last);
    assert_eq!(first, (0..=200).rev().map(handoff).collect::<Vec<_>>());
    Ok(())
}

#[test]
fn exact_page_has_no_next_cursor_and_unknown_or_ambiguous_cursors_fail_closed() -> Result<(), Error> {
    let mut rows: Vec<_> = (0..ACTIVITY_LIMIT).map(handoff).collect();
    assert_eq!(paginate(&mut rows, None, |row| row)?, None);
    assert!(matches!(
        paginate(&mut rows, Some("absent"), |row| row),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        paginate(&mut rows, Some(""), |row| row),
        Err(Error::InvalidInput)
    ));
    rows.push(handoff(0));
    assert!(matches!(
        paginate(&mut rows, Some("message-000"), |row| row),
        Err(Error::InvalidHistory)
    ));
    Ok(())
}
