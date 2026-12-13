//! Preserve complete artifact search results across the component host boundary.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use trogonai_harness_wasmtime_host::terminal::trogonstack::trogonai::artifacts::{
    self, Content, ContentValue, Lifetime, Payload,
};
use trogonai_harness_wasmtime_host::{HostState, engine, store};
use wasmtime::Store;
use wasmtime::component::{HasSelf, Resource};

async fn text_artifact(text: &str) -> (Store<HostState>, u32, String) {
    let engine = engine().expect("component engine");
    let mut store = store(&engine, HostState::default());
    let artifact = store
        .run_concurrent(async |accessor| {
            let scope = <HasSelf<HostState> as artifacts::HostWithStore<HostState>>::current_scope(accessor)
                .await
                .expect("scope");
            let reference = <HasSelf<HostState> as artifacts::HostScopeWithStore<HostState>>::put(
                accessor,
                Resource::new_borrow(scope.rep()),
                Payload::RichContent(vec![Content {
                    value: ContentValue::Text(text.to_owned()),
                    annotations_json: None,
                    metadata_json: None,
                }]),
                Lifetime::Session,
            )
            .await
            .expect("text artifact");
            <HasSelf<HostState> as artifacts::HostScopeWithStore<HostState>>::open(
                accessor,
                Resource::new_borrow(scope.rep()),
                reference,
            )
            .await
            .expect("open text artifact")
        })
        .await
        .expect("host execution")
        .rep();
    let bytes = store
        .run_concurrent(async |accessor| {
            <HasSelf<HostState> as artifacts::HostArtifactWithStore<HostState>>::read(
                accessor,
                Resource::new_borrow(artifact),
                0,
                u32::MAX,
            )
            .await
        })
        .await
        .expect("host execution")
        .expect("read text artifact")
        .bytes;
    (store, artifact, String::from_utf8(bytes).expect("rich text"))
}

async fn search(
    store: &mut Store<HostState>,
    artifact: u32,
    query: &str,
    start: u64,
    limit: u32,
) -> artifacts::SearchPage {
    store
        .run_concurrent(async |accessor| {
            <HasSelf<HostState> as artifacts::HostArtifactWithStore<HostState>>::search_text(
                accessor,
                Resource::new_borrow(artifact),
                query.to_owned(),
                start,
                limit,
            )
            .await
        })
        .await
        .expect("host execution")
        .expect("search text artifact")
}

#[tokio::test]
async fn artifact_search_pages_return_every_match_without_skipping_lookahead() {
    let (mut store, artifact, text) = text_artifact("needle needle needle needle needle").await;
    let expected = text
        .match_indices("needle")
        .map(|(offset, _)| offset as u64)
        .collect::<Vec<_>>();
    for limit in [1, 2, 5, 6] {
        let mut found = Vec::new();
        let mut start = 0;
        for _ in 0..=expected.len() {
            let page = search(&mut store, artifact, "needle", start, limit).await;
            assert!(page.hits.len() <= limit as usize);
            found.extend(page.hits.iter().map(|hit| hit.byte_offset));
            if let Some(next) = page.next_offset {
                assert!(page.truncated);
                assert_eq!(Some(&next), expected.get(found.len()), "limit {limit}");
                start = next;
            } else {
                assert!(!page.truncated);
                break;
            }
        }
        assert_eq!(found, expected, "limit {limit}");
    }
}

#[tokio::test]
async fn artifact_search_resumes_at_the_first_unreturned_utf8_match() {
    let (mut store, artifact, text) = text_artifact("αéβéγé").await;
    let expected = text
        .match_indices('é')
        .map(|(offset, _)| offset as u64)
        .collect::<Vec<_>>();
    let first = search(&mut store, artifact, "é", 0, 1).await;
    assert_eq!(first.hits[0].byte_offset, expected[0]);
    assert_eq!(first.next_offset, Some(expected[1]));
    let second = search(&mut store, artifact, "é", first.next_offset.expect("next match"), 2).await;
    assert_eq!(
        second.hits.iter().map(|hit| hit.byte_offset).collect::<Vec<_>>(),
        expected[1..]
    );
    assert!(!second.truncated);
    assert_eq!(second.next_offset, None);
}

#[tokio::test]
async fn artifact_search_zero_limit_keeps_the_first_match_available() {
    let (mut store, artifact, text) = text_artifact("needle needle").await;
    let first_offset = text.find("needle").expect("first match") as u64;
    let empty_page = search(&mut store, artifact, "needle", 0, 0).await;
    assert!(empty_page.hits.is_empty());
    assert!(empty_page.truncated);
    assert_eq!(empty_page.next_offset, Some(first_offset));
    let resumed = search(
        &mut store,
        artifact,
        "needle",
        empty_page.next_offset.expect("unreturned match"),
        2,
    )
    .await;
    assert_eq!(resumed.hits.len(), 2);
    assert_eq!(resumed.hits[0].byte_offset, first_offset);
    assert!(!resumed.truncated);
    assert_eq!(resumed.next_offset, None);
}

#[tokio::test]
async fn artifact_search_without_matches_has_no_resume_cursor() {
    let (mut store, artifact, _) = text_artifact("content").await;
    for (query, limit) in [("missing", 0), ("missing", 1), ("", 0), ("", 1)] {
        let page = search(&mut store, artifact, query, 0, limit).await;
        assert!(page.hits.is_empty());
        assert!(!page.truncated);
        assert_eq!(page.next_offset, None);
    }
}

const SEARCH_TEXT_BYTE_BUDGET: usize = 8 * 1024 * 1024;

async fn bounded_search_pages_preserve_matches(content: &str) {
    let (mut store, artifact, text) = text_artifact(content).await;
    let expected = text
        .match_indices("needle")
        .map(|(offset, _)| offset as u64)
        .collect::<Vec<_>>();
    assert!(text.len() * expected.len() > SEARCH_TEXT_BYTE_BUDGET);
    let mut found = Vec::new();
    let mut start = 0;
    let mut pages = 0;
    for _ in 0..=expected.len() {
        let page = search(&mut store, artifact, "needle", start, 1_000).await;
        pages += 1;
        assert!(!page.hits.is_empty(), "each non-final cursor must make progress");
        let returned_bytes: usize = page.hits.iter().map(|hit| hit.text.len()).sum();
        assert!(
            returned_bytes <= SEARCH_TEXT_BYTE_BUDGET,
            "returned line text exceeds the host byte ceiling: {returned_bytes}"
        );
        assert!(page.hits.iter().all(|hit| hit.text == text));
        found.extend(page.hits.iter().map(|hit| hit.byte_offset));
        if let Some(next) = page.next_offset {
            assert!(page.truncated);
            assert_eq!(Some(&next), expected.get(found.len()));
            start = next;
        } else {
            assert!(!page.truncated);
            break;
        }
    }
    assert!(pages > 1, "byte admission must page before the count ceiling");
    assert_eq!(found, expected);
}

#[tokio::test]
async fn artifact_search_caps_aggregate_returned_line_bytes_without_skipping_matches() {
    let content = format!("{}{}", "needle ".repeat(256), "x".repeat(64 * 1024));
    bounded_search_pages_preserve_matches(&content).await;
}

#[tokio::test]
async fn artifact_search_charges_utf8_bytes_rather_than_character_count() {
    let content = format!("{}{}", "needle ".repeat(256), "é".repeat(32 * 1024));
    bounded_search_pages_preserve_matches(&content).await;
}

#[tokio::test]
async fn artifact_search_keeps_encoded_newlines_and_utf8_matches_on_their_stored_line() {
    let (mut store, artifact, text) = text_artifact("é\né\né").await;
    assert!(!text.contains('\n'), "public rich-content encoding is compact JSON");
    let absent = search(&mut store, artifact, "\n", 0, 1_000).await;
    assert!(absent.hits.is_empty());
    assert_eq!(absent.next_offset, None);
    assert!(!absent.truncated);
    for query in ["é", r"\n"] {
        let expected = text.match_indices(query).map(|(at, _)| at as u64).collect::<Vec<_>>();
        let mut found = Vec::new();
        let mut start = 0;
        for _ in 0..=expected.len() {
            let page = search(&mut store, artifact, query, start, 1).await;
            assert!(page.hits.iter().all(|hit| hit.line == 1 && hit.text == text));
            found.extend(page.hits.iter().map(|hit| hit.byte_offset));
            assert_eq!(page.next_offset, expected.get(found.len()).copied());
            assert_eq!(page.truncated, page.next_offset.is_some());
            if let Some(next) = page.next_offset {
                start = next;
            } else {
                break;
            }
        }
        assert_eq!(found, expected);
    }
}
