use super::*;

#[test]
fn a_url_that_fits_is_recorded_whole() {
    let url = "https://example.com/a/path?query=1";
    assert_eq!(FetchedUrl::new(url).as_str(), url);
    assert!(FetchedUrl::default().is_empty());
}

#[test]
fn a_long_url_is_cut_on_a_character_boundary() {
    let long = format!("https://example.com/{}", "é".repeat(200));
    let recorded = FetchedUrl::new(&long);

    assert!(recorded.as_str().len() <= FetchedUrl::MAX_BYTES);
    assert!(long.starts_with(recorded.as_str()));
    assert!(recorded.as_str().ends_with('é'));
}

#[test]
fn a_url_exactly_at_the_bound_is_not_shortened() {
    let exact = "x".repeat(FetchedUrl::MAX_BYTES);
    assert_eq!(FetchedUrl::new(&exact).as_str(), exact);

    let over = "x".repeat(FetchedUrl::MAX_BYTES + 1);
    assert_eq!(FetchedUrl::new(&over).as_str().len(), FetchedUrl::MAX_BYTES);
}

#[test]
fn a_fetch_that_never_reached_a_server_reports_no_status() {
    let completion = WebFetchCompletion::default();
    assert_eq!(completion.status, None);
    assert_eq!(completion.duration, Duration::ZERO);
    assert_eq!(completion.artifact_state, WebFetchArtifactState::None);
}

#[test]
fn a_search_reports_what_each_query_found() {
    let progress = WebSearchProgress::ResultsReceived {
        query: "rust wasm".to_owned(),
        result_count: 8,
    };
    let encoded = serde_json::to_string(&progress).expect("progress encodes");
    assert!(encoded.contains("\"results_received\""));
    assert_eq!(
        serde_json::from_str::<WebSearchProgress>(&encoded).expect("progress decodes"),
        progress,
    );
}

#[test]
fn a_fetch_completion_survives_a_round_trip_through_json() {
    let completion = WebFetchCompletion {
        url: FetchedUrl::new("https://example.com/page"),
        bytes: 4_096,
        status: Some(200),
        duration: Duration::from_millis(320),
        cache_hit: true,
        artifact_state: WebFetchArtifactState::Stored,
    };

    let encoded = serde_json::to_string(&completion).expect("a completion encodes");
    assert_eq!(
        serde_json::from_str::<WebFetchCompletion>(&encoded).expect("a completion decodes"),
        completion,
    );
}
