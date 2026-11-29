use super::*;

#[test]
fn full_transcript_page_range_stays_bounded_at_the_tail() {
    let request = Request {
        content_revision: 41,
        cols: 80,
        anchor: Anchor::Tail,
    };
    let range = source_range(request, 10_000);

    assert_eq!(range.end, 10_000);
    assert_eq!(range.len(), MAX_SOURCE_ENTRIES);
}

#[test]
fn full_transcript_page_range_centers_an_entry_without_crossing_bounds() {
    let middle = source_range(
        Request {
            content_revision: 42,
            cols: 120,
            anchor: Anchor::EntryIndex(5_000),
        },
        10_000,
    );
    assert!(middle.start <= 5_000);
    assert!(middle.end > 5_000);
    assert_eq!(middle.len(), MAX_SOURCE_ENTRIES);

    let head = source_range(
        Request {
            content_revision: 42,
            cols: 120,
            anchor: Anchor::EntryIndex(0),
        },
        3,
    );
    assert_eq!(head, SourceRange { start: 0, end: 3 });
}

#[test]
fn full_transcript_page_request_identity_includes_revision_width_and_anchor() {
    let request = Request {
        content_revision: 73,
        cols: 96,
        anchor: Anchor::Tail,
    };
    assert!(same_request(
        request,
        Request {
            content_revision: 73,
            cols: 96,
            anchor: Anchor::Tail,
        }
    ));
    assert!(!same_request(
        request,
        Request {
            content_revision: 72,
            cols: 96,
            anchor: Anchor::Tail,
        }
    ));
    assert!(!same_request(
        request,
        Request {
            content_revision: 73,
            cols: 80,
            anchor: Anchor::Tail,
        }
    ));
    assert!(!same_request(
        request,
        Request {
            content_revision: 73,
            cols: 96,
            anchor: Anchor::EntryIndex(42),
        }
    ));
}

#[test]
fn full_transcript_page_surface_ignores_revisions_but_not_width_or_anchor() {
    let original = Request {
        content_revision: 73,
        cols: 96,
        anchor: Anchor::Tail,
    };
    let mut changed = original;
    changed.content_revision = 74;
    assert!(same_surface(original, changed));

    changed.cols = 80;
    assert!(!same_surface(original, changed));
    changed.cols = original.cols;
    changed.anchor = Anchor::EntryIndex(42);
    assert!(!same_surface(original, changed));
}

#[test]
fn full_transcript_page_navigation_stops_at_document_boundaries() {
    let previous = previous_anchor(SourceRange { start: 256, end: 512 });
    assert_eq!(previous, Some(Anchor::EntryIndex(255)));
    assert_eq!(previous_anchor(SourceRange { start: 0, end: 256 }), None);

    let next = next_anchor(SourceRange { start: 256, end: 512 }, 1_000);
    assert_eq!(next, Some(Anchor::EntryIndex(512)));
    assert_eq!(next_anchor(SourceRange { start: 744, end: 1_000 }, 1_000), None);
}
