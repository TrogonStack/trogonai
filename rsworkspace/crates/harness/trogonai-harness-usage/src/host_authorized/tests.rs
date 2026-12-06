use super::*;

#[test]
fn host_requests_carry_no_guest_authority_and_accept_only_canonical_ranges() {
    let range = DayRange {
        first: UtcDay::civil(2026, 10, 1),
        last: UtcDay::civil(2026, 10, 30),
    };
    let request = Request::new(range).unwrap();
    let http = request.http();
    assert_eq!(Request::from_url(&http.url), Some(request));
    assert!(!http.headers.contains_key("authorization"));
    assert!(!http.headers.contains_key("x-vercel-ai-gateway-team"));
    assert!(Request::from_url(&http.url.replace("2026-10-30", "2026-02-30")).is_none());
    assert!(Request::from_url(&format!("{}&teamId=other", http.url)).is_none());
    assert!(Request::from_url(&http.url.replace("https:", "http:")).is_none());
    assert!(
        Request::new(DayRange {
            first: range.last,
            last: range.first
        })
        .is_none()
    );
}
