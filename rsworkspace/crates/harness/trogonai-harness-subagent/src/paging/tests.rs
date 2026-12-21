use super::*;

#[test]
fn a_page_size_is_one_a_page_could_be() {
    assert_eq!(PageLimit::new(0), Err(ValidationError::InvalidPageLimit));
    assert_eq!(
        PageLimit::new(MAX_PAGE_LIMIT + 1),
        Err(ValidationError::InvalidPageLimit)
    );
    assert_eq!(PageLimit::default().get(), DEFAULT_PAGE_LIMIT);
    assert_eq!(
        PageLimit::new(MAX_PAGE_LIMIT).expect("the largest page is a page"),
        PageLimit(MAX_PAGE_LIMIT)
    );
}

#[test]
fn a_cursor_reads_back_the_way_it_was_written() {
    let cursor = Cursor {
        generation: 7,
        offset: 42,
    };
    assert_eq!(cursor.to_string(), "v1:7:42");
    assert_eq!(Cursor::parse("v1:7:42"), Ok(cursor));
}

#[test]
fn nothing_this_crate_did_not_write_is_a_cursor() {
    for text in ["", "v1", "v1:7", "v2:7:42", "v1:7:42:9", "v1:x:42", "v1:7:x"] {
        assert_eq!(Cursor::parse(text), Err(ValidationError::InvalidCursor));
    }
}

#[test]
fn the_first_page_starts_at_the_start_and_says_whether_there_is_more() {
    let limit = PageLimit::new(2).expect("two is a page size");
    assert_eq!(
        decide_page(5, 1, None, limit),
        PageDecision::Page(PageWindow {
            start: 0,
            end: 2,
            has_more: true,
        })
    );
    assert_eq!(
        decide_page(
            5,
            1,
            Some(Cursor {
                generation: 1,
                offset: 4,
            }),
            limit
        ),
        PageDecision::Page(PageWindow {
            start: 4,
            end: 5,
            has_more: false,
        })
    );
}

#[test]
fn a_cursor_into_a_run_that_no_longer_exists_is_stale() {
    let limit = PageLimit::default();
    assert_eq!(
        decide_page(
            5,
            2,
            Some(Cursor {
                generation: 1,
                offset: 0,
            }),
            limit
        ),
        PageDecision::StaleCursor
    );
    assert_eq!(
        decide_page(
            5,
            1,
            Some(Cursor {
                generation: 1,
                offset: 6,
            }),
            limit
        ),
        PageDecision::StaleCursor
    );
}

#[test]
fn a_page_that_would_run_off_the_end_of_a_number_ends_at_the_end_of_the_items() {
    let limit = PageLimit::new(MAX_PAGE_LIMIT).expect("the largest page is a page");
    assert_eq!(
        decide_page(
            5,
            1,
            Some(Cursor {
                generation: 1,
                offset: usize::MAX - 1,
            }),
            limit
        ),
        PageDecision::StaleCursor
    );
    assert_eq!(
        decide_page(
            usize::MAX,
            1,
            Some(Cursor {
                generation: 1,
                offset: usize::MAX - 1
            }),
            limit
        ),
        PageDecision::Page(PageWindow {
            start: usize::MAX - 1,
            end: usize::MAX,
            has_more: false,
        })
    );
}
