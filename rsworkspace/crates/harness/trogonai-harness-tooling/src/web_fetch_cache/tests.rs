use std::cell::RefCell;
use std::time::Duration;

use trogonai_harness_host::memory::FixedClock;

use super::*;

struct Store {
    id: String,
    handles: RefCell<Vec<String>>,
    readable: bool,
}

impl Store {
    fn named(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            handles: RefCell::new(Vec::new()),
            readable: true,
        }
    }

    fn holding(id: &str, handle: &str) -> Self {
        let store = Self::named(id);
        store.handles.borrow_mut().push(handle.to_owned());
        store
    }

    fn unreadable(id: &str) -> Self {
        Self {
            readable: false,
            ..Self::named(id)
        }
    }

    fn forget(&self, handle: &str) {
        self.handles.borrow_mut().retain(|held| held != handle);
    }
}

impl ArtifactPresence for Store {
    fn id(&self) -> &str {
        &self.id
    }

    fn contains(&self, handle: &str) -> Result<bool, ArtifactStoreUnreadableError> {
        if !self.readable {
            return Err(ArtifactStoreUnreadableError("the store is gone".to_owned()));
        }
        Ok(self.handles.borrow().iter().any(|held| held == handle))
    }
}

fn cache(clock: &Arc<FixedClock>, limits: CacheLimits) -> WebFetchCache {
    WebFetchCache::new(clock.clone(), limits)
}

fn limits(max_converted_bytes: usize, max_entries: usize, max_metadata_bytes: usize) -> CacheLimits {
    CacheLimits {
        max_converted_bytes,
        max_entries,
        max_metadata_bytes,
    }
}

fn page(url: &str, converted_content: &str) -> CachedPage {
    CachedPage {
        submitted_url: url.to_owned(),
        final_url: url.to_owned(),
        status: HttpStatus::new(200),
        mime_type: "text/plain".to_owned(),
        content_kind: Kind::Text,
        converted_content: converted_content.to_owned(),
        artifact_ref: None,
    }
}

fn binary(url: &str, store_id: &str, handle: &str) -> CachedPage {
    CachedPage {
        submitted_url: url.to_owned(),
        final_url: url.to_owned(),
        status: HttpStatus::new(200),
        mime_type: "application/pdf".to_owned(),
        content_kind: Kind::Binary,
        converted_content: String::new(),
        artifact_ref: Some(ArtifactRef {
            store_id: store_id.to_owned(),
            handle: handle.to_owned(),
            display_path: "artifacts/report.pdf".to_owned(),
            byte_count: 9,
        }),
    }
}

#[test]
fn a_page_read_once_is_read_again_from_here() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = cache(&clock, CacheLimits::default());

    cache
        .insert(page("https://example.com/a", "hello"))
        .expect("a small page fits");

    let hit = cache
        .lookup("https://example.com/a", None)
        .expect("no store to ask")
        .expect("the page was just cached");
    assert_eq!(hit.converted_content, "hello");
    assert_eq!(hit.final_url, "https://example.com/a");
}

#[test]
fn a_page_nobody_fetched_is_not_here() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = cache(&clock, CacheLimits::default());

    let miss = cache
        .lookup("https://example.com/never", None)
        .expect("no store to ask");
    assert!(miss.is_none());
}

#[test]
fn a_page_older_than_a_quarter_of_an_hour_is_worth_fetching_again() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = cache(&clock, CacheLimits::default());
    cache
        .insert(page("https://example.com/a", "hello"))
        .expect("a small page fits");

    clock.advance(TIME_TO_LIVE + Duration::from_millis(1));

    let miss = cache.lookup("https://example.com/a", None).expect("no store to ask");
    assert!(miss.is_none());
    assert!(cache.is_empty());
    assert_eq!(cache.converted_bytes(), 0);
}

#[test]
fn holding_more_text_than_allowed_forgets_what_was_read_longest_ago() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = cache(&clock, limits(10, 8, 4096));

    for url in ["a", "b", "c"] {
        cache
            .insert(page(&format!("https://example.com/{url}"), "12345"))
            .expect("a five byte page fits");
    }

    assert_eq!(cache.entry_count(), 2);
    assert!(
        cache
            .lookup("https://example.com/a", None)
            .expect("no store to ask")
            .is_none()
    );
    assert!(
        cache
            .lookup("https://example.com/c", None)
            .expect("no store to ask")
            .is_some()
    );
    assert_eq!(cache.converted_bytes(), 10);
}

#[test]
fn a_page_read_recently_outlives_one_read_longer_ago() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = cache(&clock, limits(10, 8, 4096));
    cache
        .insert(page("https://example.com/a", "12345"))
        .expect("a five byte page fits");
    cache
        .insert(page("https://example.com/b", "12345"))
        .expect("a five byte page fits");

    cache
        .lookup("https://example.com/a", None)
        .expect("no store to ask")
        .expect("a is still here");
    cache
        .insert(page("https://example.com/c", "12345"))
        .expect("a five byte page fits");

    assert!(
        cache
            .lookup("https://example.com/a", None)
            .expect("no store to ask")
            .is_some()
    );
    assert!(
        cache
            .lookup("https://example.com/b", None)
            .expect("no store to ask")
            .is_none()
    );
}

#[test]
fn a_page_handed_back_stays_whole_after_the_cache_forgets_it() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = cache(&clock, limits(6, 8, 4096));
    cache
        .insert(page("https://example.com/a", "abc"))
        .expect("a three byte page fits");

    let hit = cache
        .lookup("https://example.com/a", None)
        .expect("no store to ask")
        .expect("a was just cached");
    cache
        .insert(page("https://example.com/b", "defghi"))
        .expect("a six byte page fits");

    assert!(
        cache
            .lookup("https://example.com/a", None)
            .expect("no store to ask")
            .is_none()
    );
    assert_eq!(hit.converted_content, "abc");
}

#[test]
fn a_cache_of_long_urls_forgets_rather_than_grows() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = cache(&clock, limits(1024, 2, 120));

    for url in ["a", "b", "c"] {
        cache
            .insert(page(&format!("https://example.com/{url}"), ""))
            .expect("an empty page fits");
    }

    assert!(cache.entry_count() <= 2);
    assert!(cache.metadata_bytes() <= 120);
}

#[test]
fn a_page_fetched_again_replaces_the_one_it_supersedes() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = cache(&clock, CacheLimits::default());
    cache
        .insert(page("https://example.com/a", "old"))
        .expect("a small page fits");
    cache
        .insert(page("https://example.com/a", "new"))
        .expect("a small page fits");

    assert_eq!(cache.entry_count(), 1);
    assert_eq!(cache.converted_bytes(), 3);
    let hit = cache
        .lookup("https://example.com/a", None)
        .expect("no store to ask")
        .expect("a is here");
    assert_eq!(hit.converted_content, "new");
}

#[test]
fn a_page_too_large_to_keep_still_displaces_the_one_it_replaces() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = cache(&clock, limits(4, 8, 4096));
    cache
        .insert(page("https://example.com/a", "old"))
        .expect("a three byte page fits");

    cache
        .insert(page("https://example.com/a", "far too long"))
        .expect("declining to keep it is not an error");

    assert!(cache.is_empty());
    assert_eq!(cache.converted_bytes(), 0);
}

#[test]
fn a_page_larger_than_trogonai_converts_is_refused_rather_than_kept() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = cache(&clock, CacheLimits::default());

    let refusal = cache.insert(page(
        "https://example.com/a",
        &"x".repeat(MAX_CONVERTED_CONTENT_BYTES + 1),
    ));

    assert_eq!(refusal, Err(InsertError::ContentTooLarge));
    assert!(cache.is_empty());
}

#[test]
fn an_artifact_is_only_the_artifact_the_store_that_wrote_it_still_holds() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = cache(&clock, CacheLimits::default());
    let wrote_it = Store::holding("store-a", "handle-1");
    let did_not = Store::holding("store-b", "handle-1");
    cache
        .insert(binary("https://example.com/report.pdf", "store-a", "handle-1"))
        .expect("a page with no converted text fits");

    let hit = cache
        .lookup("https://example.com/report.pdf", Some(&wrote_it))
        .expect("the store answered")
        .expect("the artifact is still there");
    assert_eq!(
        hit.artifact_ref.expect("a binary page names its artifact").store_id,
        "store-a"
    );

    assert!(
        cache
            .lookup("https://example.com/report.pdf", Some(&did_not))
            .expect("the store answered")
            .is_none()
    );
    assert!(
        cache
            .lookup("https://example.com/report.pdf", Some(&wrote_it))
            .expect("the store answered")
            .is_none()
    );
}

#[test]
fn an_artifact_nobody_can_vouch_for_takes_its_page_with_it() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = cache(&clock, CacheLimits::default());
    cache
        .insert(binary("https://example.com/report.pdf", "store-a", "handle-1"))
        .expect("a page with no converted text fits");

    assert!(
        cache
            .lookup("https://example.com/report.pdf", None)
            .expect("there was nothing to ask")
            .is_none()
    );
    assert!(cache.is_empty());
}

#[test]
fn an_artifact_that_is_no_longer_there_takes_its_page_with_it() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = cache(&clock, CacheLimits::default());
    let store = Store::holding("store-a", "handle-1");
    cache
        .insert(binary("https://example.com/report.pdf", "store-a", "handle-1"))
        .expect("a page with no converted text fits");
    store.forget("handle-1");

    assert!(
        cache
            .lookup("https://example.com/report.pdf", Some(&store))
            .expect("the store answered")
            .is_none()
    );
    assert!(cache.is_empty());
}

#[test]
fn a_store_that_cannot_be_asked_is_not_a_store_that_said_no() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = cache(&clock, CacheLimits::default());
    let store = Store::unreadable("store-a");
    cache
        .insert(binary("https://example.com/report.pdf", "store-a", "handle-1"))
        .expect("a page with no converted text fits");

    let unreadable = cache.lookup("https://example.com/report.pdf", Some(&store));

    let Err(ArtifactStoreUnreadableError(reason)) = unreadable else {
        panic!("an unreadable store is not an answer");
    };
    assert_eq!(reason, "the store is gone");
    assert_eq!(cache.entry_count(), 1);
}

#[test]
fn forgetting_a_page_leaves_the_binary_it_named_where_it_is() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = cache(&clock, limits(1024, 1, 4096));
    let store = Store::holding("store-a", "handle-1");
    cache
        .insert(binary("https://example.com/report.pdf", "store-a", "handle-1"))
        .expect("a page with no converted text fits");
    cache
        .insert(page("https://example.com/next", "next"))
        .expect("a four byte page fits");

    assert!(
        cache
            .lookup("https://example.com/report.pdf", Some(&store))
            .expect("the store answered")
            .is_none()
    );
    assert!(store.contains("handle-1").expect("the store answered"));
}
