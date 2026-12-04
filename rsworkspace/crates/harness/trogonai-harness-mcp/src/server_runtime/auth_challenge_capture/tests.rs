use super::*;
use crate::contract::ServerConfig;
use crate::server_runtime::catalog::ServerState;
use crate::server_runtime::server::NoLegacyUrlWaiters;

#[derive(Default)]
struct RecordingWaiters {
    called_off: std::cell::RefCell<Vec<(String, u64)>>,
}

impl LegacyUrlWaiters for RecordingWaiters {
    fn cancel_for_server(&self, server_name: &str, connection_generation: u64) {
        self.called_off
            .borrow_mut()
            .push((server_name.to_owned(), connection_generation));
    }
}

fn server() -> McpServer {
    McpServer::configured(ServerConfig {
        name: "docs".to_owned(),
        ..ServerConfig::default()
    })
}

#[test]
fn a_refusal_is_kept_with_everything_it_said() {
    let mut server = server();
    capture_auth_header(
        &mut server,
        Some(r#"Bearer resource_metadata="https://docs.test/.well-known", scope="read""#),
        &NoLegacyUrlWaiters,
    )
    .expect("nothing is being given up");
    let challenge = server.pending_auth_challenge.as_ref().expect("the challenge is kept");
    assert_eq!(
        challenge.resource_metadata.as_deref(),
        Some("https://docs.test/.well-known"),
    );
    assert_eq!(challenge.scope.as_deref(), Some("read"));
}

#[test]
fn a_refusal_names_the_command_that_fixes_it() {
    let mut server = server();
    capture_auth_header(&mut server, None, &NoLegacyUrlWaiters).expect("nothing is being given up");
    assert_eq!(server.state, ServerState::Failed);
    assert_eq!(
        server.connection.last_error.as_deref(),
        Some("Authentication required. Run /mcp auth docs, or configure bearer_token_env."),
    );
}

#[test]
fn a_header_trogonai_cannot_read_still_leaves_the_server_refusing() {
    let mut server = server();
    capture_auth_header(&mut server, Some(r#"Bearer scope="unterminated"#), &NoLegacyUrlWaiters)
        .expect("nothing is being given up");
    assert_eq!(server.pending_auth_challenge, Some(Challenge::default()));
    assert_eq!(server.state, ServerState::Failed);
}

#[test]
fn a_second_refusal_replaces_what_the_first_one_said() {
    let mut server = server();
    capture_auth_header(&mut server, Some(r#"Bearer scope="read""#), &NoLegacyUrlWaiters)
        .expect("nothing is being given up");
    capture_auth_header(&mut server, Some(r#"Bearer scope="write""#), &NoLegacyUrlWaiters)
        .expect("nothing is being given up");
    assert_eq!(
        server
            .pending_auth_challenge
            .as_ref()
            .and_then(|challenge| challenge.scope.as_deref()),
        Some("write"),
    );
}

#[test]
fn every_refusal_retires_the_answers_given_under_the_old_identity() {
    let mut server = server();
    server.connection_generation = 7;
    let waiters = RecordingWaiters::default();
    capture_auth_header(&mut server, None, &waiters).expect("nothing is being given up");
    assert_eq!(server.auth_generation, 1);
    assert_eq!(waiters.called_off.borrow().as_slice(), [("docs".to_owned(), 7)],);
}

#[test]
fn a_server_giving_up_its_credentials_keeps_nothing_and_stays_as_it_was() {
    let mut server = server();
    server.auth_logout_in_progress = true;
    let waiters = RecordingWaiters::default();
    assert_eq!(
        capture_auth_header(&mut server, None, &waiters).err(),
        Some(AuthorityChangedError),
    );
    assert!(server.pending_auth_challenge.is_none());
    assert_eq!(server.auth_generation, 0);
    assert_eq!(server.state, ServerState::Disconnected);
    assert!(waiters.called_off.borrow().is_empty());
}

#[test]
fn a_generation_at_its_ceiling_stops_rather_than_wrapping() {
    let mut server = server();
    server.auth_generation = u64::MAX;
    advance_auth_generation(&mut server, &NoLegacyUrlWaiters);
    assert_eq!(server.auth_generation, u64::MAX);
}
