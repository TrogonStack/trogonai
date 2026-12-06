use trogonai_harness_host::memory::{FixedClock, FixedTimer, OfflineTransport};

use super::*;
use crate::contract::{ConfigScope, ConfigSource};
use crate::server_runtime::catalog::ServerState;

fn config(name: &str, source: ConfigSource, scope: ConfigScope) -> McpServerConfig {
    McpServerConfig {
        name: name.to_owned(),
        source,
        scope,
        ..McpServerConfig::default()
    }
}

#[test]
fn a_server_a_source_may_configure_joins_the_set() {
    let mut servers = Vec::new();

    add_server(
        &mut servers,
        config("docs", ConfigSource::Profile, ConfigScope::Profile),
    )
    .expect("a profile may configure a profile server");

    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].config.name, "docs");
}

#[test]
fn a_profile_that_names_no_servers_has_no_set_to_hold() {
    let set = servers_from_configs(Vec::new()).expect("no servers is not a refusal");

    assert!(set.is_none());
}

#[test]
fn every_configured_server_joins_the_set_it_was_read_into() {
    let set = servers_from_configs(vec![
        config("docs", ConfigSource::Profile, ConfigScope::Profile),
        config("notes", ConfigSource::Profile, ConfigScope::Profile),
    ])
    .expect("a profile may configure profile servers")
    .expect("two servers make a set");

    assert_eq!(set.len(), 2);
    assert_eq!(set[1].config.name, "notes");
}

#[test]
fn a_source_that_may_not_set_a_scope_adds_nothing() {
    let mut servers = Vec::new();

    let refusal = add_server(&mut servers, config("docs", ConfigSource::Acp, ConfigScope::Profile))
        .expect_err("an acp client configures a session, not a profile");

    assert_eq!(refusal, AddServerError::Scope(ConfigScopeMismatchError));
    assert!(servers.is_empty());
}

#[test]
fn taking_the_set_down_leaves_every_server_disconnected() {
    let http = OfflineTransport;
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let mut servers = Vec::new();
    for name in ["docs", "notes"] {
        add_server(&mut servers, config(name, ConfigSource::Profile, ConfigScope::Profile))
            .expect("a profile may configure a profile server");
        let last = servers.last_mut().expect("the server just added");
        last.state = ServerState::Ready;
    }

    futures_executor::block_on(disconnect_all(
        &mut servers,
        PostSeams {
            http: &http,
            clock: &clock,
            timer: &timer,
        },
    ));

    assert!(servers.iter().all(|server| server.state == ServerState::Disconnected));
}
