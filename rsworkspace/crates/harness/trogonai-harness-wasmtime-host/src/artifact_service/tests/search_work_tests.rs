//! Unit tests.

use super::super::*;
use crate::terminal::trogonstack::trogonai::artifacts;
use crate::{HostState, engine, store};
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
async fn public_host_search_scans_line_number_bytes_at_most_once_per_page() {
    let content = format!("{}{}", "x".repeat(4 * 1024), "é ".repeat(1_003));
    let (mut store, artifact, text) = text_artifact(&content).await;
    let expected = text.match_indices('é').map(|(at, _)| at as u64).collect::<Vec<_>>();
    assert_eq!(expected.len(), 1_003);
    assert!(text.len() * 1_000 <= MAX_ARTIFACT_BYTES);
    let mut start = 0;
    let mut found = Vec::new();
    for _ in 0..2 {
        let before = store.data().artifacts.line_number_scan_bytes.load(Ordering::Relaxed);
        let began = std::time::Instant::now();
        let page = search(&mut store, artifact, "é", start, 1_000).await;
        let elapsed = began.elapsed();
        let scanned = store.data().artifacts.line_number_scan_bytes.load(Ordering::Relaxed) - before;
        assert!(!page.hits.is_empty());
        assert!(page.hits.iter().all(|hit| hit.line == 1 && hit.text == text));
        assert!(page.hits.iter().map(|hit| hit.text.len()).sum::<usize>() <= MAX_ARTIFACT_BYTES);
        found.extend(page.hits.iter().map(|hit| hit.byte_offset));
        assert_eq!(page.next_offset, expected.get(found.len()).copied());
        assert_eq!(page.truncated, page.next_offset.is_some());
        println!(
            "artifact_bytes={} hits={} line_scan_bytes={scanned} elapsed_ns={}",
            text.len(),
            page.hits.len(),
            elapsed.as_nanos()
        );
        assert!(
            scanned <= text.len(),
            "line-number work exceeded one artifact scan: {scanned} > {}",
            text.len()
        );
        if let Some(next) = page.next_offset {
            start = next;
        } else {
            break;
        }
    }
    assert_eq!(found, expected);
}

fn pretty_multiline_fixture(store: &mut Store<HostState>, artifact: u32) -> String {
    let mut state = store.data().artifacts.state.lock().expect("artifact state");
    let id = state.open_artifacts.get(&artifact).expect("open handle").clone();
    let stored = state.artifacts.get_mut(&id).expect("stored artifact");
    let mut value: serde_json::Value = serde_json::from_slice(&stored.bytes).expect("rich JSON");
    let item = value["content"][0].clone();
    value["content"] = serde_json::Value::Array(vec![item; 8]);
    let text = serde_json::to_string_pretty(&value).expect("pretty JSON");
    stored.reference.byte_length = text.len() as u64;
    stored.reference.sha256 = ContentHash::of(text.as_bytes()).as_bytes().to_vec();
    stored.bytes = text.as_bytes().to_vec();
    text
}

#[tokio::test]
async fn multiline_queries_keep_utf8_offsets_and_query_newlines_on_continuation_pages() {
    let (mut store, artifact, _) = text_artifact("é").await;
    // Public put emits compact JSON, so raw multiline JSON requires a private fixture.
    let text = pretty_multiline_fixture(&mut store, artifact);
    for query in ["{\n", "\n", "é"] {
        let expected = text
            .match_indices(query)
            .map(|(at, _)| {
                let line = text[..at].bytes().filter(|byte| *byte == b'\n').count() as u64 + 1;
                let line_text = text.lines().nth(line as usize - 1).expect("matching line").to_owned();
                (at as u64, line, line_text)
            })
            .collect::<Vec<_>>();
        assert!(expected.len() > 1);
        for initial in [0, expected[1].0] {
            let expected = expected
                .iter()
                .filter(|hit| hit.0 >= initial)
                .cloned()
                .collect::<Vec<_>>();
            let zero = search(&mut store, artifact, query, initial, 0).await;
            assert!(zero.hits.is_empty());
            assert!(zero.truncated);
            assert_eq!(zero.next_offset, Some(expected[0].0));
            for limit in [1, 3, 1_000] {
                let mut found = Vec::new();
                let mut start = initial;
                for _ in 0..=expected.len() {
                    let page = search(&mut store, artifact, query, start, limit).await;
                    assert!(page.hits.len() <= limit as usize);
                    assert!(!page.hits.is_empty());
                    found.extend(page.hits.into_iter().map(|hit| (hit.byte_offset, hit.line, hit.text)));
                    assert_eq!(page.next_offset, expected.get(found.len()).map(|hit| hit.0));
                    assert_eq!(page.truncated, page.next_offset.is_some());
                    if let Some(next) = page.next_offset {
                        assert!(next > start);
                        start = next;
                    } else {
                        break;
                    }
                }
                assert_eq!(found, expected, "query {query:?}, limit {limit}, initial {initial}");
            }
        }
    }
}
