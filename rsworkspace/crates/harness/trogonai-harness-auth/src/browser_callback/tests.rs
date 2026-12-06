use super::*;

#[test]
fn unrelated_requests_are_answered_with_a_not_found_page() {
    let response = render_callback_response(CallbackOutcome::Unrelated, None);
    assert!(response.starts_with("HTTP/1.1 404 Not Found\r\n"));
    assert!(response.ends_with("Not found."));
}

#[test]
fn a_successful_callback_gets_the_completion_page() {
    let response = render_callback_response(CallbackOutcome::Ok, None);
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(response.contains("<h1>Authorization complete</h1>"));
    assert!(response.contains("prefers-color-scheme:dark"));
    assert!(response.contains("<svg class=\"brand\""));
    assert!(response.ends_with("</p></main></body></html>"));
}

#[test]
fn the_success_and_error_pages_carry_the_brand_and_an_exact_content_length() {
    for outcome in [CallbackOutcome::Ok, CallbackOutcome::Failed] {
        let response = render_callback_response(outcome, None);
        let (headers, body) = response.split_once("\r\n\r\n").expect("a header block");
        assert!(body.contains("<svg class=\"brand\""));
        assert!(body.contains("--background:#fff"));
        assert!(body.contains("@media(prefers-color-scheme:dark)"));
        assert!(body.ends_with("</p></main></body></html>"));
        assert!(headers.contains(&format!("Content-Length: {}\r\n", body.len())));
    }
}

#[test]
fn every_callback_response_forbids_caching_referrers_and_framing() {
    for outcome in [CallbackOutcome::Ok, CallbackOutcome::Failed, CallbackOutcome::Unrelated] {
        let response = render_callback_response(outcome, Some("https://accounts.x.ai"));
        assert!(response.contains(
            "Vary: Origin\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: "
        ));
    }
}

#[test]
fn the_xai_cors_preflight_is_answered_with_private_network_headers() {
    let request = "OPTIONS /callback HTTP/1.1\r\n\
        Host: 127.0.0.1\r\n\
        Origin: https://accounts.x.ai\r\n\
        Access-Control-Request-Method: GET\r\n\
        Access-Control-Request-Private-Network: true\r\n\r\n";
    let parsed = parse_request(request.as_bytes(), Some("https://accounts.x.ai"))
        .expect("parses")
        .expect("present");
    assert_eq!(parsed.kind, RequestKind::Preflight);
    let response = render_preflight_response("https://accounts.x.ai");
    assert!(response.starts_with("HTTP/1.1 204 No Content\r\n"));
    assert!(response.contains("Access-Control-Allow-Origin: https://accounts.x.ai\r\n"));
    assert!(response.contains("Access-Control-Allow-Methods: GET\r\n"));
    assert!(response.contains("Access-Control-Allow-Private-Network: true\r\n"));
}

#[test]
fn a_callback_get_with_the_allowed_origin_carries_cors_on_the_response() {
    let request = "GET /callback?code=granted HTTP/1.1\r\n\
        Host: 127.0.0.1\r\n\
        Origin: https://accounts.x.ai\r\n\r\n";
    let parsed = parse_request(request.as_bytes(), Some("https://accounts.x.ai"))
        .expect("parses")
        .expect("present");
    assert_eq!(parsed.kind, RequestKind::Callback);
    assert_eq!(parsed.target, "/callback?code=granted");
    let response = render_callback_response(CallbackOutcome::Ok, parsed.cors_origin.as_deref());
    assert!(response.contains("Access-Control-Allow-Origin: https://accounts.x.ai\r\n"));
    assert!(response.contains("Content-Type: text/html; charset=utf-8\r\n"));
}

#[test]
fn a_wrong_origin_on_a_get_is_unrelated_rather_than_a_parse_failure() {
    let request = "GET /callback?code=granted HTTP/1.1\r\n\
        Host: 127.0.0.1\r\n\
        Origin: https://evil.example\r\n\r\n";
    let parsed = parse_request(request.as_bytes(), Some("https://accounts.x.ai"))
        .expect("parses")
        .expect("present");
    assert_eq!(parsed.kind, RequestKind::Unrelated);
}
