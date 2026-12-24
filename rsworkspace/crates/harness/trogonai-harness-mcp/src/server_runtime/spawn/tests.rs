use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::memory::ScriptedChild;
use trogonai_harness_host::{Attached, ParentEnvironment, ProcessError};

use super::*;
use crate::contract::{EnvVar, McpTransport};
use crate::server_runtime::catalog::McpServerConfig;

/// A host that starts what a scripted child would and keeps what it was
/// asked to start.
struct Recorder {
    child: ScriptedChild,
    started: Mutex<Vec<Command>>,
}

impl Recorder {
    fn new() -> Self {
        Self {
            child: ScriptedChild::new(),
            started: Mutex::new(Vec::new()),
        }
    }

    fn started(&self) -> Vec<Command> {
        self.started.lock().expect("no test holds this twice").clone()
    }
}

#[async_trait::async_trait]
impl ProcessAttach for Recorder {
    async fn attach(&self, command: Command) -> Result<Attached, ProcessError> {
        self.started
            .lock()
            .expect("no test holds this twice")
            .push(command.clone());
        self.child.attach(command).await
    }
}

fn server() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    })
}

#[test]
fn a_started_child_becomes_the_connection_and_spends_a_generation() {
    let child = ScriptedChild::new();
    let mut server = server();

    block_on(spawn_stdio_server(
        &mut server,
        &child,
        &MapEnvironment::new(),
        Command::new("server"),
    ))
    .expect("the scripted child starts");

    assert_eq!(server.next_generation, 2);
    assert_eq!(
        server
            .connection
            .transport
            .stdio()
            .expect("the child is the connection")
            .connection_generation(),
        1
    );
}

fn trogonai_environment() -> MapEnvironment {
    MapEnvironment::new()
        .with("HOME", "/home/trogonai")
        .with("LOGNAME", "trogonai")
        .with("PATH", "/usr/bin")
        .with("SHELL", "/bin/sh")
        .with("TERM", "xterm")
        .with("USER", "trogonai")
        .with("TROGONAI_AGENT_API_KEY", "secret")
}

fn start(server: &mut McpServer, environment: &MapEnvironment) -> Command {
    let host = Recorder::new();
    block_on(spawn_stdio_server(server, &host, environment, Command::new("server")))
        .expect("the scripted child starts");
    let started = host.started();
    assert_eq!(started.len(), 1);
    started[0].clone()
}

#[test]
fn a_child_gets_only_the_allowlisted_names_of_trogonais_environment() {
    let mut server = server();

    let started = start(&mut server, &trogonai_environment());

    let names: Vec<&str> = started.env.keys().map(String::as_str).collect();
    assert_eq!(names, ["HOME", "LOGNAME", "PATH", "SHELL", "TERM", "USER"]);
    assert_eq!(started.parent_environment, ParentEnvironment::Cleared);
}

#[test]
fn a_named_environment_is_added_to_the_allowlist_and_wins() {
    let mut server = server();
    server.connection.env = vec![
        EnvVar {
            key: "TOKEN".to_owned(),
            value: "opaque".to_owned(),
        },
        EnvVar {
            key: "PATH".to_owned(),
            value: "/custom".to_owned(),
        },
    ];

    let started = start(&mut server, &trogonai_environment());

    assert_eq!(started.env.get("TOKEN").map(String::as_str), Some("opaque"));
    assert_eq!(started.env.get("PATH").map(String::as_str), Some("/custom"));
    assert_eq!(started.env.get("HOME").map(String::as_str), Some("/home/trogonai"));
    assert!(!started.env.contains_key("TROGONAI_AGENT_API_KEY"));
    assert_eq!(started.parent_environment, ParentEnvironment::Cleared);
}

#[test]
fn an_exported_shell_function_is_not_passed_on() {
    let mut server = server();
    let environment = MapEnvironment::new()
        .with("SHELL", "() { :; }")
        .with("HOME", "/home/trogonai");

    let started = start(&mut server, &environment);

    assert!(!started.env.contains_key("SHELL"));
    assert!(started.env.contains_key("HOME"));
}

#[test]
fn a_server_with_no_generations_left_starts_nothing() {
    let child = ScriptedChild::new();
    let mut server = server();
    server.next_generation = u64::MAX;

    let error = block_on(spawn_stdio_server(
        &mut server,
        &child,
        &MapEnvironment::new(),
        Command::new("server"),
    ))
    .expect_err("there is no generation to start under");

    assert_eq!(error, SpawnError::GenerationExhausted);
    assert!(!server.connection.transport.is_connected());
}
