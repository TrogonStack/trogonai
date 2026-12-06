use super::*;
use futures_executor::block_on;
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use trogonai_harness_host::{CancelToken, Command, ExitStatus};

#[cfg(unix)]
mod lifecycle_tests;

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "trogonai-docker-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).expect("workspace");
        Self(root)
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn owner() -> OwnerId {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    OwnerId::new(format!(
        "{:016x}{:016x}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
    .expect("owner")
}

/// A daemon that shares the host's user IDs, answered without asking one.
fn shared() -> Result<DaemonUsers, ProcessError> {
    Ok(DaemonUsers::Shared)
}

/// A rootless daemon, answered without asking one.
fn rootless() -> Result<DaemonUsers, ProcessError> {
    Ok(DaemonUsers::Rootless)
}

/// The value given right after `flag`, if the arguments name it.
fn flag_value<'a>(arguments: &'a [String], flag: &str) -> Option<&'a str> {
    arguments
        .windows(2)
        .find(|pair| pair[0] == flag)
        .map(|pair| pair[1].as_str())
}

fn image() -> String {
    format!("sha256:{}", "a".repeat(64))
}
fn backend(workspace: &Workspace) -> DockerBackend {
    DockerBackend::new(&workspace.0, image(), owner()).expect("backend")
}

#[test]
fn configuration_cannot_turn_an_image_or_owner_into_docker_options() {
    let workspace = Workspace::new();
    assert!(DockerBackend::new(&workspace.0, "--privileged", owner()).is_err());
    assert!(DockerBackend::new(&workspace.0, "ubuntu:latest", owner()).is_err());
    assert!(OwnerId::new("anything,label=other").is_err());
    assert!(DockerBackend::new("/", image(), owner()).is_err());
}

#[test]
fn a_relative_home_is_unset_and_cannot_match_a_workspace() {
    let workspace = Workspace::new();
    let environment = trogonai_harness_host::MapEnvironment::new().with("HOME", "relative/home");
    assert!(!workspace_is_home_directory(&environment, &workspace.0));
}

#[test]
fn an_absolute_home_matching_the_workspace_is_recognized() {
    let workspace = Workspace::new();
    let canonical = workspace.0.canonicalize().expect("canonicalizable");
    let environment = trogonai_harness_host::MapEnvironment::new()
        .with("HOME", canonical.to_str().expect("a temp directory is utf-8"));
    assert!(workspace_is_home_directory(&environment, &canonical));
}

#[test]
fn only_the_workspace_is_mounted_and_network_and_privilege_are_disabled() {
    let workspace = Workspace::new();
    let backend = backend(&workspace);
    let arguments = backend
        .create_arguments(&Command::new("/bin/sh"), "owned", shared)
        .expect("request");
    assert_eq!(arguments.iter().filter(|value| value.as_str() == "--mount").count(), 1);
    for required in [
        "--network=none",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--pull=never",
        "--log-driver=none",
    ] {
        assert!(arguments.iter().any(|value| value == required), "{required}");
    }
    assert!(!arguments.iter().any(|value| value.contains("docker.sock")));
    assert!(
        arguments
            .iter()
            .any(|value| value == &format!("{OWNER_LABEL}={}", backend.owner.as_str()))
    );
}

#[test]
fn a_rootless_daemon_is_recognized_among_its_security_options() {
    assert_eq!(
        daemon_users_from_security_options(br#"["name=seccomp,profile=builtin","name=rootless","name=cgroupns"]"#)
            .expect("options"),
        DaemonUsers::Rootless
    );
    assert_eq!(
        daemon_users_from_security_options(br#"["name=seccomp,profile=builtin","name=cgroupns"]"#).expect("options"),
        DaemonUsers::Shared
    );
}

#[test]
fn an_unreadable_security_report_is_refused_rather_than_guessed() {
    assert!(daemon_users_from_security_options(b"not json").is_err());
    assert!(daemon_users_from_security_options(br#"{"name":"rootless"}"#).is_err());
}

#[test]
fn a_rootless_daemon_runs_the_container_as_its_own_root_and_keeps_privileges_dropped() {
    let workspace = Workspace::new();
    let backend = backend(&workspace);
    let arguments = backend
        .create_arguments(&Command::new("/bin/sh"), "owned", rootless)
        .expect("request");
    assert_eq!(flag_value(&arguments, "--user"), Some("0:0"));
    for required in ["--cap-drop=ALL", "--security-opt=no-new-privileges"] {
        assert!(arguments.iter().any(|value| value == required), "{required}");
    }
}

#[cfg(unix)]
#[test]
fn a_shared_daemon_runs_the_container_as_the_calling_user() {
    let workspace = Workspace::new();
    let backend = backend(&workspace);
    let arguments = backend
        .create_arguments(&Command::new("/bin/sh"), "owned", shared)
        .expect("request");
    let expected = format!(
        "{}:{}",
        rustix::process::getuid().as_raw(),
        rustix::process::getgid().as_raw()
    );
    assert_eq!(flag_value(&arguments, "--user"), Some(expected.as_str()));
}

#[test]
fn outside_workspace_and_secret_environment_are_refused_before_delivery() {
    let workspace = Workspace::new();
    let backend = backend(&workspace);
    assert!(
        backend
            .create_arguments(&Command::new("sh").current_dir("/"), "owned", || {
                panic!("a request refused locally never asks the daemon")
            })
            .is_err()
    );
    let mut command = Command::new("sh");
    command.env.insert("CREDENTIAL".into(), "not-a-real-secret".into());
    assert!(backend.create_arguments(&command, "owned", shared).is_err());
}

#[test]
fn the_agent_name_reaches_the_container_and_nothing_else_does() {
    let workspace = Workspace::new();
    let backend = backend(&workspace);
    let mut command = Command::new("/bin/sh");
    AgentIdentity::TROGONAI.announce_to(&mut command);

    let arguments = backend
        .create_arguments(&command, "owned", shared)
        .expect("the agent name is not a secret");

    let image = arguments
        .iter()
        .position(|value| *value == image())
        .expect("the image is named");
    let announced = arguments
        .windows(2)
        .position(|pair| pair[0] == "--env" && pair[1] == "AI_AGENT=trogonai-agent")
        .expect("the agent name is forwarded");
    assert!(announced < image, "{arguments:?}");
    assert_eq!(arguments.iter().filter(|value| value.as_str() == "--env").count(), 1);

    command.env.insert("AI_AGENT".into(), "other-agent".into());
    assert!(backend.create_arguments(&command, "owned", shared).is_err());
}

#[cfg(unix)]
#[test]
fn sockets_inside_the_workspace_cannot_be_mounted() {
    let workspace = Workspace::new();
    let _socket = std::os::unix::net::UnixListener::bind(workspace.0.join("engine.sock")).expect("socket");
    assert!(DockerBackend::new(&workspace.0, image(), owner()).is_err());
}

#[cfg(unix)]
#[test]
fn a_symlinked_working_directory_cannot_escape_the_workspace() {
    let workspace = Workspace::new();
    std::os::unix::fs::symlink("/", workspace.0.join("outside")).expect("symlink");
    let backend = backend(&workspace);
    assert!(
        backend
            .create_arguments(
                &Command::new("sh").current_dir(workspace.0.join("outside")),
                "owned",
                shared
            )
            .is_err()
    );
}

#[test]
fn cancellation_before_delivery_does_not_need_a_daemon() {
    let workspace = Workspace::new();
    let backend = backend(&workspace);
    let cancel = CancelToken::new();
    cancel.cancel();
    let result = block_on(backend.execute(ExecutionRequest {
        command: Command::new("sh"),
        cancel,
        output_limit: 100,
    }));
    assert!(matches!(result, Err(ExecutionError::Cancelled)));
}

#[test]
fn absent_executor_never_runs_the_command_on_the_host() {
    let workspace = Workspace::new();
    let mut backend = backend(&workspace);
    backend.docker = None;
    let result = block_on(backend.execute(ExecutionRequest {
        command: Command::new("touch").arg(workspace.0.join("must-not-exist").display().to_string()),
        cancel: CancelToken::new(),
        output_limit: 100,
    }));
    assert!(matches!(result, Ok(ExecutionOutcome::NotThere)));
    assert!(!workspace.0.join("must-not-exist").exists());
}

fn live(workspace: &Workspace) -> DockerBackend {
    let image = SystemEnv
        .var("TROGONAI_AGENT_DOCKER_TEST_IMAGE")
        .expect("set TROGONAI_AGENT_DOCKER_TEST_IMAGE to an existing digest-pinned image with /bin/sh");
    DockerBackend::new(&workspace.0, image, owner()).expect("backend")
}

fn run(
    backend: &DockerBackend,
    script: &str,
    timeout: Duration,
    output_limit: usize,
) -> Result<ExecutionOutcome<ProcessOutput>, ExecutionError> {
    block_on(backend.execute(ExecutionRequest {
        command: Command::new("/bin/sh").arg("-c").arg(script).timeout(timeout),
        cancel: CancelToken::new(),
        output_limit,
    }))
}

#[test]
#[ignore = "requires Docker and TROGONAI_AGENT_DOCKER_TEST_IMAGE"]
fn real_container_sees_workspace_but_no_host_environment_or_external_network() {
    let workspace = Workspace::new();
    let backend = live(&workspace);
    let outcome = run(&backend, "printf result > /workspace/result; test -z \"$TROGONAI_AGENT_DOCKER_TEST_IMAGE\" || exit 2; test ! -S /var/run/docker.sock || exit 3; test ! -d /sys/class/net/eth0 || exit 4; touch /outside 2>/dev/null && exit 5; printf stdout; printf stderr >&2", Duration::from_secs(10), 1024).expect("completed");
    let ExecutionOutcome::Ran(result) = outcome else {
        panic!("command did not run")
    };
    assert_eq!(result.status, ExitStatus::Code(0));
    assert_eq!(result.stdout, b"stdout");
    assert_eq!(result.stderr, b"stderr");
    assert_eq!(
        std::fs::read(workspace.0.join("result")).expect("host result"),
        b"result"
    );
    backend.cleanup_orphans().expect("cleanup");
}

#[test]
#[ignore = "requires Docker and TROGONAI_AGENT_DOCKER_TEST_IMAGE"]
fn real_container_timeout_cancellation_and_output_limit_release_the_container() {
    let workspace = Workspace::new();
    let backend = live(&workspace);
    assert!(matches!(
        run(&backend, "sleep 60", Duration::from_millis(200), 1024),
        Err(ExecutionError::TimedOut)
    ));
    assert!(matches!(
        run(&backend, "printf 0123456789", Duration::from_secs(10), 3),
        Err(ExecutionError::OutputLimit)
    ));
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    let thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        stop.cancel();
    });
    assert!(matches!(
        block_on(backend.execute(ExecutionRequest {
            command: Command::new("/bin/sh").arg("-c").arg("sleep 60"),
            cancel,
            output_limit: 1024
        })),
        Err(ExecutionError::Cancelled)
    ));
    thread.join().expect("cancel thread");
    let reply = control::control(
        backend.executable().expect("Docker executable"),
        &[
            "ps".into(),
            "--all".into(),
            "--quiet".into(),
            "--filter".into(),
            format!("label={OWNER_LABEL}={}", backend.owner.as_str()),
        ],
    )
    .expect("containers");
    assert!(reply.stdout.is_empty(), "owned containers remain");
}

struct TestBroker {
    address: std::net::SocketAddr,
}
impl EgressBroker for TestBroker {
    fn connection_token(&self) -> &[u8; 32] {
        &[0; 32]
    }
    fn local_addr(&self) -> std::net::SocketAddr {
        self.address
    }
    fn ca_pem(&self) -> &str {
        "-----BEGIN CERTIFICATE-----\ntransport-test-public-certificate\n-----END CERTIFICATE-----\n"
    }
}

#[test]
#[ignore = "requires Docker and TROGONAI_AGENT_DOCKER_TEST_IMAGE built from image/Dockerfile"]
fn real_pipe_relay_multiplexes_without_enabling_network_and_drop_reclaims_every_container() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("host broker listener");
    let address = listener.local_addr().expect("address");
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for _ in 0..2 {
            let (mut connection, _) = listener.accept().expect("relayed connection");
            requests.push(std::thread::spawn(move || {
                connection
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .expect("deadline");
                let mut token = [1; 32];
                connection.read_exact(&mut token).expect("host authentication");
                assert_eq!(token, [0; 32]);
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    connection.read_exact(&mut byte).expect("request");
                    request.push(byte[0]);
                    assert!(request.len() < 8192);
                }
                assert!(String::from_utf8_lossy(&request).starts_with("GET http://example.invalid/"));
                connection
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 65536\r\nConnection: close\r\n\r\n")
                    .expect("headers");
                connection.write_all(&vec![b'a'; 65536]).expect("body");
            }));
        }
        for request in requests {
            request.join().expect("request worker");
        }
    });
    let workspace = Workspace::new();
    let backend = live(&workspace).with_egress(Arc::new(TestBroker { address }));
    let script = "curl --silent --show-error --fail http://example.invalid/one > /workspace/one & first=$!; curl --silent --show-error --fail http://example.invalid/two > /workspace/two & second=$!; wait \"$first\" || exit 2; wait \"$second\" || exit 3; test ! -d /sys/class/net/eth0 || exit 4; curl --noproxy '*' --silent --max-time 1 http://1.1.1.1/ && exit 5; printf relay-ok";
    let ExecutionOutcome::Ran(output) = run(&backend, script, Duration::from_secs(20), 1024).expect("relayed command")
    else {
        panic!("ran")
    };
    assert_eq!(
        output.status,
        ExitStatus::Code(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"relay-ok");
    assert_eq!(std::fs::read(workspace.0.join("one")).expect("one").len(), 65536);
    assert_eq!(std::fs::read(workspace.0.join("two")).expect("two").len(), 65536);
    server.join().expect("broker server");
    let stream = block_on(backend.start(Pipeline::of(vec![Command::new("/bin/sh").arg("-c").arg("sleep 60")])))
        .expect("running command");
    drop(stream);
    let reply = control::control(
        backend.executable().expect("Docker executable"),
        &[
            "ps".into(),
            "--all".into(),
            "--quiet".into(),
            "--filter".into(),
            format!("label={OWNER_LABEL}={}", backend.owner.as_str()),
        ],
    )
    .expect("containers");
    assert!(
        reply.stdout.is_empty(),
        "owned containers remain after dropping relay stream"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires Docker and TROGONAI_AGENT_DOCKER_TEST_IMAGE"]
fn a_command_that_ran_but_lost_its_result_is_unknown_delivery_and_never_retried_locally() {
    let workspace = Workspace::new();
    let mut backend = live(&workspace);
    let wrapper = workspace.0.join("docker-with-lost-inspection");
    std::fs::write(
        &wrapper,
        "#!/bin/sh\nif test \"$1\" = inspect; then printf invalid-state; exit 0; fi\nexec docker \"$@\"\n",
    )
    .expect("daemon wrapper");
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).expect("executable");
    backend.docker = Some(wrapper);
    let result = run(
        &backend,
        "printf ran >> /workspace/delivered",
        Duration::from_secs(10),
        1024,
    );
    assert!(matches!(result, Err(ExecutionError::DeliveryUnknown(_))));
    assert_eq!(
        std::fs::read(workspace.0.join("delivered")).expect("command executed"),
        b"ran"
    );
    backend.cleanup_orphans().expect("cleanup remains usable");
}

#[test]
#[ignore = "requires Docker and TROGONAI_AGENT_DOCKER_TEST_IMAGE"]
fn orphan_cleanup_is_exactly_scoped_to_the_owner_label() {
    let workspace = Workspace::new();
    let owned = live(&workspace);
    let other = live(&workspace);
    let owned_name = format!("trogonai-{}-orphan", owned.owner.as_str());
    let other_name = format!("trogonai-{}-orphan", other.owner.as_str());
    for (backend, name) in [(&owned, &owned_name), (&other, &other_name)] {
        let docker = backend.executable().expect("Docker executable");
        let arguments = backend
            .create_arguments(&Command::new("/bin/sh").arg("-c").arg("exit 0"), name, || {
                backend.daemon_users(docker)
            })
            .expect("create request");
        assert!(
            control::control(docker, &arguments)
                .expect("create orphan")
                .status
                .success()
        );
    }
    owned.cleanup_orphans().expect("reap owned orphan");
    let other_exists = control::control(
        other.executable().expect("Docker executable"),
        &["inspect".into(), other_name.clone()],
    )
    .expect("inspect other owner")
    .status
    .success();
    other.cleanup_orphans().expect("cleanup other owner fixture");
    assert!(other_exists, "another owner's container was removed");
    let ours_exists = control::control(
        owned.executable().expect("Docker executable"),
        &["inspect".into(), owned_name],
    )
    .expect("inspect cleaned owner")
    .status
    .success();
    assert!(!ours_exists, "orphan survived cleanup");
}

#[cfg(unix)]
#[test]
fn a_workspace_controlled_docker_executable_is_refused_before_launch() {
    const CHILD_WORKSPACE: &str = "TROGONAI_AGENT_DOCKER_BINARY_TEST_CHILD";
    if let Some(workspace) = SystemEnv.var_os(CHILD_WORKSPACE) {
        assert!(
            DockerBackend::new(PathBuf::from(workspace), image(), owner()).is_err(),
            "a workspace executable must never become the host Docker adapter"
        );
        return;
    }
    let workspace = Workspace::new();
    let fake = workspace.0.join("docker");
    std::fs::write(&fake, "#!/bin/sh\nexit 0\n").expect("workspace executable");
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).expect("executable");
    let mut paths = vec![workspace.0.clone()];
    paths.extend(std::env::split_paths(&SystemEnv.var_os("PATH").unwrap_or_default()));
    let result = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "tests::a_workspace_controlled_docker_executable_is_refused_before_launch",
            "--nocapture",
        ])
        .env(CHILD_WORKSPACE, &workspace.0)
        .env("PATH", std::env::join_paths(paths).expect("path list"))
        .output()
        .expect("isolated environment test");
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stdout));
}
