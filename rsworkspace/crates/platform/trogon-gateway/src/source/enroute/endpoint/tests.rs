use super::*;

#[test]
fn keeps_authority_and_path() {
    let endpoint = EnrouteEndpoint::new("https://example.com/api/enroute/hooks").unwrap();
    assert_eq!(endpoint.authority(), "example.com");
    assert_eq!(endpoint.path(), "/api/enroute/hooks");
}

#[test]
fn includes_a_port_only_when_the_url_has_one() {
    let with_port = EnrouteEndpoint::new("http://gateway.internal:8080/sources/enroute/primary/webhook").unwrap();
    assert_eq!(with_port.authority(), "gateway.internal:8080");
    let default_port = EnrouteEndpoint::new("https://example.com:443/hooks").unwrap();
    assert_eq!(default_port.authority(), "example.com");
}

#[test]
fn lowercases_the_host_and_ignores_query_and_fragment() {
    let endpoint = EnrouteEndpoint::new("https://Example.COM/hooks?x=1#frag").unwrap();
    assert_eq!(endpoint.authority(), "example.com");
    assert_eq!(endpoint.path(), "/hooks");
}

#[test]
fn rejects_unusable_urls() {
    assert!(matches!(
        EnrouteEndpoint::new("not a url"),
        Err(EnrouteEndpointError::Invalid(_))
    ));
    assert_eq!(
        EnrouteEndpoint::new("ftp://example.com/x"),
        Err(EnrouteEndpointError::UnsupportedScheme)
    );
    assert_eq!(
        EnrouteEndpoint::new("https://user:pw@example.com/x"),
        Err(EnrouteEndpointError::Credentials)
    );
}
