use super::GuestPreviewRequest;

#[test]
fn admits_application_routes_and_reserves_guest_control() {
    for path in ["/", "/assets/Q1%20report", "/caf%C3%A9", "/_sandbox-ui"] {
        assert!(GuestPreviewRequest::allows_application_path(path));
    }
    for path in ["", "relative", "/_sandbox", "/_sandbox/status"] {
        assert!(!GuestPreviewRequest::allows_application_path(path));
    }
}
