use super::*;

fn header(name: &str, value: &str) -> HttpHeader {
    HttpHeader {
        name: name.to_owned(),
        value: value.to_owned(),
    }
}

#[test]
fn a_token_is_never_sent_where_somebody_on_the_way_could_read_it() {
    assert_eq!(
        validate_endpoint("http://example.com:8080/mcp"),
        Err(EndpointError::Insecure)
    );
    assert_eq!(
        validate_endpoint("http://example.com/mcp"),
        Err(EndpointError::Insecure)
    );
    assert_eq!(validate_endpoint("https://example.com/mcp"), Ok(()));
}

#[test]
fn a_server_running_on_this_machine_may_be_reached_without_encryption() {
    for url in [
        "http://127.0.0.1:3000/mcp",
        "http://localhost:3000/mcp",
        "http://LocalHost:3000/mcp",
        "http://[::1]:3000/mcp",
    ] {
        assert_eq!(validate_endpoint(url), Ok(()), "{url}");
    }
}

#[test]
fn a_loopback_address_without_a_port_is_not_a_server_somebody_meant_to_name() {
    assert_eq!(validate_endpoint("http://localhost/mcp"), Err(EndpointError::Insecure));
}

#[test]
fn credentials_written_into_the_url_are_refused_before_the_scheme_is_read() {
    assert_eq!(
        validate_endpoint("https://user:secret@example.com/mcp"),
        Err(EndpointError::Invalid)
    );
    assert_eq!(
        validate_endpoint("https://example.com/mcp#section"),
        Err(EndpointError::Invalid)
    );
    assert_eq!(validate_endpoint("not a url"), Err(EndpointError::Invalid));
    assert_eq!(validate_endpoint("https:///mcp"), Err(EndpointError::Invalid));
}

#[test]
fn a_header_the_transport_owns_cannot_be_overridden_from_a_config_file() {
    for name in ["Content-Length", "MCP-Session-Id", "mcp-param-anything"] {
        assert_eq!(
            validate_static_headers(&[header(name, "value")]),
            Err(HeaderError::Reserved),
            "{name}"
        );
    }
}

#[test]
fn a_value_carrying_a_newline_would_be_a_second_header_nobody_wrote() {
    assert_eq!(
        validate_static_headers(&[header("X-Trace", "one\r\nX-Admin: yes")]),
        Err(HeaderError::InvalidValue)
    );
    assert_eq!(validate_header_value("one\ttwo"), Ok(()));
}

#[test]
fn a_name_that_is_not_a_header_name_is_refused_before_its_value_is_read() {
    assert_eq!(
        validate_static_headers(&[header("X Trace", "\n")]),
        Err(HeaderError::InvalidName)
    );
    assert_eq!(
        validate_static_headers(&[header("", "value")]),
        Err(HeaderError::InvalidName)
    );
}

#[test]
fn the_same_header_written_twice_in_two_casings_is_still_written_twice() {
    assert_eq!(
        validate_static_headers(&[header("X-Trace", "one"), header("x-trace", "two")]),
        Err(HeaderError::Duplicate)
    );
}

#[test]
fn headers_a_person_actually_configured_are_sent_as_written() {
    assert_eq!(
        validate_static_headers(&[
            header("X-Trace", "one"),
            header("X-Tenant", "acme"),
            header("X-Empty", ""),
        ]),
        Ok(())
    );
}
