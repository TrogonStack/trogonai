//! Session menu search pages retain ordering and eligible match floors.
#![allow(clippy::unwrap_used)]
use std::num::NonZeroUsize;
use trogonai_harness_session::ResumableSessionContinuation;
use trogonai_harness_session::{
    SessionSummary,
    catalog::{filtered_count, summary_at},
    summary_index::{PageOptions, resumable_page},
};
use trogonai_harness_types::{SessionId, time::UnixMillis};

fn summary(id: &str, time: i64, title: &str) -> SessionSummary {
    let mut summary = SessionSummary::new(
        SessionId::new(id).unwrap(),
        UnixMillis::new(1),
        UnixMillis::new(time),
        1,
    );
    summary.title = Some(title.into());
    summary.display_metadata_present = true;
    summary
}

#[test]
fn fuzzy_search_counts_selects_and_pages_the_same_stable_session_order() {
    let summaries = [
        summary("new", 30, "review changes"),
        summary("mid", 20, "release notes"),
        summary("old", 10, "release tasks"),
    ];
    assert_eq!(filtered_count(&summaries, "rls"), 2);
    assert_eq!(summary_at(&summaries, "rls", 0).unwrap().id.as_str(), "mid");
    let page = resumable_page(
        &summaries,
        &PageOptions::new(NonZeroUsize::new(1).unwrap()).matching("rls"),
    );
    assert_eq!(page.summaries[0].id.as_str(), "mid");
    assert!(page.has_more);
    let exact = resumable_page(
        &summaries,
        &PageOptions::new(NonZeroUsize::new(1).unwrap()).matching("release notes"),
    );
    assert_eq!(exact.summaries[0].id.as_str(), "mid");
    assert!(!exact.has_more);
}

#[test]
fn later_pages_keep_the_collection_literal_floor() {
    let summaries = [summary("new", 30, "model"), summary("old", 10, "mode-line")];
    let options = PageOptions::new(NonZeroUsize::new(1).unwrap()).matching("model");
    let first = resumable_page(&summaries, &options);
    assert!(!first.has_more);
    let next = resumable_page(
        &summaries,
        &options.after(ResumableSessionContinuation {
            updated_at_ms: summaries[0].updated_at_ms,
            id: summaries[0].id.clone(),
        }),
    );
    assert!(next.summaries.is_empty());
}

#[test]
fn an_excluded_active_session_does_not_set_the_visible_literal_floor() {
    let summaries = [summary("new", 30, "model"), summary("old", 10, "mode-line")];
    let options = PageOptions::new(NonZeroUsize::new(1).unwrap())
        .matching("model")
        .excluding(summaries[0].id.clone());
    let page = resumable_page(&summaries, &options);
    assert_eq!(page.summaries[0].id.as_str(), "old");
}
