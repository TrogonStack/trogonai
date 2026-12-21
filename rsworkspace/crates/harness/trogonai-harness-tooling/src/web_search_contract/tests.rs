use super::*;

#[test]
fn a_backend_is_the_same_backend_when_it_is_the_same_registered_value() {
    let expected = SearchBackendId::new("provider.one");

    assert_eq!(expected, SearchBackendId::new(String::from("provider.one")));
    assert_ne!(expected, SearchBackendId::new("provider.two"));
}

#[test]
fn taking_the_results_out_moves_them_and_keeps_them_in_order() {
    let mut response = ProviderResponse {
        content: vec![
            ResultItem::Commentary(String::from("researching")),
            ResultItem::ErrorText(String::from("bounded failure")),
        ],
        ..ProviderResponse::default()
    };

    let output = Output {
        query: String::from("zig"),
        results: response.take_content(),
        duration: Duration::from_millis(1),
        ..Output::default()
    };

    assert!(response.content.is_empty());
    assert_eq!(
        output.results,
        vec![
            ResultItem::Commentary(String::from("researching")),
            ResultItem::ErrorText(String::from("bounded failure")),
        ]
    );
}

#[test]
fn a_request_with_no_domains_named_is_a_request_with_no_filters() {
    let plain = Request {
        query: String::from("zig"),
        ..Request::default()
    };
    assert_eq!(plain.filters(), RequestedFilters::default());

    let filtered = Request {
        query: String::from("zig"),
        allowed_domains: vec![String::from("ziglang.org")],
        ..Request::default()
    };
    assert_eq!(
        filtered.filters(),
        RequestedFilters {
            allowed_domains: true,
            blocked_domains: false,
        }
    );
}
