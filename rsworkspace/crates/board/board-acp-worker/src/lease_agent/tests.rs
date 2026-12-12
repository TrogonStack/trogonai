use std::time::Duration;

use trogon_std::env::InMemoryEnv;

use super::*;

#[test]
fn the_agent_command_is_split_on_whitespace() {
    let command = AgentCommand::parse("  trogonai-agent  acp --log-file a.log ").unwrap();
    assert_eq!(command.program, "trogonai-agent");
    assert_eq!(command.args, ["acp", "--log-file", "a.log"]);
    assert!(AgentCommand::parse("   ").is_err());
}

#[test]
fn settings_default_to_the_harness_agent_on_the_default_port() {
    let (port, command) = settings_from_env(&InMemoryEnv::new()).unwrap();
    assert_eq!(port, DEFAULT_AGENT_PORT);
    assert!(command.program.ends_with("trogonai-agent"));
    assert_eq!(command.args, ["acp"]);
}

#[cfg(unix)]
fn executable(path: &std::path::Path) {
    std::fs::write(path, "#!/bin/sh\n").unwrap();
    let mode = <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755);
    std::fs::set_permissions(path, mode).unwrap();
}

#[cfg(unix)]
#[test]
fn a_bare_agent_name_is_found_on_the_search_path() {
    let root = std::env::temp_dir().join(format!("lease-agent-{}", ulid::Ulid::generate()));
    let (empty, plain, bin) = (root.join("empty"), root.join("plain"), root.join("bin"));
    for dir in [&empty, &plain, &bin] {
        std::fs::create_dir_all(dir).unwrap();
    }
    // A file that can't run earlier on the path doesn't hide the agent.
    std::fs::write(plain.join("my-agent"), "").unwrap();
    executable(&bin.join("my-agent"));
    let search = std::env::join_paths([&empty, &plain, &bin]).unwrap();
    let search = search.to_str().unwrap();
    assert_eq!(find_program("my-agent", search), bin.join("my-agent").to_str().unwrap());
    assert_eq!(find_program("missing-agent", search), "missing-agent");
    assert_eq!(find_program("./my-agent", search), "./my-agent");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn settings_come_from_the_lease_environment() {
    let env = InMemoryEnv::new();
    env.set(AGENT_PORT_ENV, "7411");
    env.set(AGENT_COMMAND_ENV, "/opt/my-agent --acp");
    let (port, command) = settings_from_env(&env).unwrap();
    assert_eq!(port, 7411);
    assert_eq!(command.program, "/opt/my-agent");
    assert_eq!(command.args, ["--acp"]);

    env.set(AGENT_PORT_ENV, "not-a-port");
    assert!(settings_from_env(&env).is_err());
}

async fn serving(command: &str) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let command = AgentCommand::parse(command).unwrap();
    tokio::spawn(serve(listener, command));
    address
}

#[cfg(unix)]
#[tokio::test]
async fn each_connection_talks_to_an_agent_of_its_own() {
    let address = serving("cat").await;
    for line in ["first\n", "second\n"] {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(line.as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
        let mut echoed = String::new();
        tokio::time::timeout(Duration::from_secs(10), stream.read_to_string(&mut echoed))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(echoed, line);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_probe_that_sends_nothing_starts_no_agent() {
    // An agent that cannot start: a connection that speaks would fail, one
    // that only probes ends quietly and leaves the server serving.
    let address = serving("/nonexistent/agent").await;
    let probe = TcpStream::connect(address).await.unwrap();
    drop(probe);
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(b"hello\n").await.unwrap();
    let mut rest = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut rest))
        .await
        .unwrap();
    // The agent never started, so the connection closes without a reply.
    assert!(read.map_or(true, |count| count == 0));
}
