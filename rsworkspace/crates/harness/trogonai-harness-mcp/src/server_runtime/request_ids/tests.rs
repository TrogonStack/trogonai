use super::*;
use crate::contract::ServerConfig;

fn server(transport: McpTransport) -> McpServer {
    McpServer::configured(ServerConfig {
        name: "alpha".to_owned(),
        transport,
        ..ServerConfig::default()
    })
}

#[test]
fn http_ids_are_handed_out_in_order_and_never_twice() {
    let mut server = server(McpTransport::Http);
    assert_eq!(reserve_http_request_id(&mut server), Ok(1));
    assert_eq!(reserve_http_request_id(&mut server), Ok(2));
    assert_eq!(reserve_http_request_id(&mut server), Ok(3));
}

#[test]
fn an_id_the_far_side_could_not_read_back_is_never_issued() {
    let mut server = server(McpTransport::Http);
    server.http_next_request_id = MAX_REQUEST_ID;
    assert_eq!(reserve_http_request_id(&mut server), Ok(MAX_REQUEST_ID));
    assert_eq!(
        reserve_http_request_id(&mut server),
        Err(RequestError::RequestIdExhausted),
    );
}

#[test]
fn a_child_process_that_is_gone_has_no_ids_to_give() {
    let mut server = server(McpTransport::Stdio);
    assert_eq!(
        next_feature_request_id(&mut server),
        Err(RequestError::ConnectionClosed),
    );
}

#[test]
fn a_server_over_http_takes_feature_ids_from_its_own_counter() {
    let mut server = server(McpTransport::Sse);
    assert_eq!(next_feature_request_id(&mut server), Ok(1));
    assert_eq!(server.http_next_request_id, 2);
}

#[test]
fn a_fetch_that_has_no_server_yet_counts_for_itself() {
    let mut server = server(McpTransport::Http);
    let mut next_request_id = 7;
    let mut ids = HttpRequestIds::Local(&mut next_request_id);
    assert_eq!(ids.reserve(&mut server), Ok(7));
    assert_eq!(ids.reserve(&mut server), Ok(8));
    assert_eq!(next_request_id, 9);
    assert_eq!(server.http_next_request_id, 1);
}

#[test]
fn a_local_counter_at_its_ceiling_stops_rather_than_wrapping() {
    let mut server = server(McpTransport::Http);
    let mut next_request_id = u64::MAX - 1;
    let mut ids = HttpRequestIds::Local(&mut next_request_id);
    assert_eq!(ids.reserve(&mut server), Ok(u64::MAX - 1));
    assert_eq!(ids.reserve(&mut server), Err(RequestError::RequestIdExhausted),);
}

#[test]
fn a_run_on_a_server_takes_the_server_own_counter_forward() {
    let mut server = server(McpTransport::Http);
    let mut ids = HttpRequestIds::Server;
    assert_eq!(ids.reserve(&mut server), Ok(1));
    assert_eq!(ids.reserve(&mut server), Ok(2));
    assert_eq!(server.http_next_request_id, 3);
}
