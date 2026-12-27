use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use bollard::models::{PortBinding, PortMap};
use bytes::Bytes;
use futures::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use trogon_sandbox_contract::{GuestArchitecture, GuestRuntime};

use super::{BollardEngine, TestLifeline, collect_stream, container_cpus, host_cpus, non_empty};
use crate::{ContainerHardening, ContainerRunSpec, DockerEngine, DockerError, LifelineTie};

fn spec() -> ContainerRunSpec {
    ContainerRunSpec {
        name: "n".to_string(),
        image: "img:1".to_string(),
        memory_mib: 512,
        cpu: 2.0,
        disk_mib: None,
        env: vec![],
        binds: vec![],
        network_mode: "bridge".to_string(),
        entrypoint_override: None,
        cmd_override: None,
        working_dir: None,
        user: None,
        cap_add: vec![],
        cap_drop: vec![],
        exposed_ports: vec![],
        hardening: ContainerHardening::default(),
        labels: BTreeMap::new(),
    }
}

#[test]
fn cpus_are_clamped_to_the_host_and_a_floor() {
    assert_eq!(container_cpus(8.0, 4.0), 4.0);
    assert_eq!(container_cpus(0.0, 4.0), 0.1);
    assert_eq!(container_cpus(1.5, 4.0), 1.5);
    assert!(host_cpus() >= 1.0);
}

#[test]
fn a_daemon_without_cpu_limits_gets_no_nano_cpus() {
    let host = BollardEngine::container_config(&spec(), false)
        .host_config
        .unwrap_or_default();
    assert_eq!(host.nano_cpus, None);
    assert_eq!(host.memory, Some(512 * 1024 * 1024));
}

#[test]
fn non_empty_maps_empty_to_none() {
    assert_eq!(non_empty::<u8>(&[]), None);
    assert_eq!(non_empty(&[1u8, 2]), Some(vec![1, 2]));
}

#[test]
fn plain_spec_sets_memory_cpu_and_auto_remove() {
    let config = BollardEngine::container_config(&spec(), true);
    let host = config.host_config.unwrap_or_default();
    assert_eq!(config.image.as_deref(), Some("img:1"));
    assert_eq!(host.memory, Some(512 * 1024 * 1024));
    assert_eq!(host.memory_swap, None);
    assert_eq!(host.network_mode.as_deref(), Some("bridge"));
    assert_eq!(host.auto_remove, Some(true));
    assert!(host.nano_cpus.is_some_and(|nano| nano > 0));
    assert!(host.binds.is_none() && host.cap_add.is_none() && host.cap_drop.is_none());
    assert!(host.port_bindings.is_none() && host.storage_opt.is_none());
    assert!(config.env.is_none() && config.labels.is_none() && config.exposed_ports.is_none());
}

#[test]
fn disk_quota_becomes_a_storage_option() {
    let mut spec = spec();
    spec.disk_mib = Some(2048);
    let host = BollardEngine::container_config(&spec, true)
        .host_config
        .unwrap_or_default();
    assert_eq!(
        host.storage_opt,
        Some(HashMap::from([("size".to_string(), "2048m".to_string())]))
    );
}

#[test]
fn overrides_env_labels_and_capabilities_are_forwarded() {
    let mut spec = spec();
    spec.env = vec!["A=1".to_string()];
    spec.binds = vec!["/a:/b".to_string()];
    spec.entrypoint_override = Some(vec![]);
    spec.cmd_override = Some(vec!["sleep".to_string()]);
    spec.working_dir = Some("/w".to_string());
    spec.user = Some("1000".to_string());
    spec.cap_add = vec!["CHOWN".to_string()];
    spec.cap_drop = vec!["ALL".to_string()];
    spec.labels = BTreeMap::from([("k".to_string(), "v".to_string())]);
    let config = BollardEngine::container_config(&spec, true);
    let host = config.host_config.clone().unwrap_or_default();
    assert_eq!(config.env, Some(vec!["A=1".to_string()]));
    assert_eq!(config.entrypoint, Some(vec![]));
    assert_eq!(config.cmd, Some(vec!["sleep".to_string()]));
    assert_eq!(config.working_dir.as_deref(), Some("/w"));
    assert_eq!(config.user.as_deref(), Some("1000"));
    assert_eq!(config.labels, Some(HashMap::from([("k".to_string(), "v".to_string())])));
    assert_eq!(host.binds, Some(vec!["/a:/b".to_string()]));
    assert_eq!(host.cap_add, Some(vec!["CHOWN".to_string()]));
    assert_eq!(host.cap_drop, Some(vec!["ALL".to_string()]));
}

#[test]
fn secure_hardening_is_forwarded() {
    let mut spec = spec();
    spec.hardening = ContainerHardening::secure();
    spec.hardening.readonly_rootfs = true;
    spec.hardening.runtime = Some("runsc".to_string());
    spec.hardening.tmpfs = vec![("/tmp".to_string(), "rw".to_string())];
    let host = BollardEngine::container_config(&spec, true)
        .host_config
        .unwrap_or_default();
    assert_eq!(host.memory_swap, host.memory);
    assert_eq!(host.pids_limit, Some(4096));
    assert_eq!(host.readonly_rootfs, Some(true));
    assert_eq!(host.security_opt, Some(vec!["no-new-privileges".to_string()]));
    assert_eq!(host.runtime.as_deref(), Some("runsc"));
    assert_eq!(host.shm_size, Some(256 * 1024 * 1024));
    assert_eq!(
        host.tmpfs,
        Some(HashMap::from([("/tmp".to_string(), "rw".to_string())]))
    );
}

#[test]
fn exposed_ports_bind_to_loopback_with_an_ephemeral_host_port() {
    let mut spec = spec();
    spec.exposed_ports = vec![8080];
    let config = BollardEngine::container_config(&spec, true);
    assert_eq!(config.exposed_ports, Some(vec!["8080/tcp".to_string()]));
    let bindings = config
        .host_config
        .and_then(|host| host.port_bindings)
        .unwrap_or_default();
    let binding = bindings.get("8080/tcp").cloned().flatten().unwrap_or_default();
    assert_eq!(binding.len(), 1);
    assert_eq!(binding[0].host_ip.as_deref(), Some("127.0.0.1"));
    assert_eq!(binding[0].host_port.as_deref(), Some("0"));
}

#[test]
fn port_endpoints_skip_unbound_ports() {
    let ports: PortMap = HashMap::from([
        (
            "80/tcp".to_string(),
            Some(vec![PortBinding {
                host_ip: None,
                host_port: Some("32768".to_string()),
            }]),
        ),
        ("81/tcp".to_string(), None),
        ("82/tcp".to_string(), Some(vec![])),
        (
            "83/tcp".to_string(),
            Some(vec![PortBinding {
                host_ip: None,
                host_port: None,
            }]),
        ),
    ]);
    let endpoints = BollardEngine::resolve_port_endpoints(&[80, 81, 82, 83, 84], &ports);
    assert_eq!(endpoints.len(), 1);
    assert_eq!(endpoints.get(&80).map(String::as_str), Some("127.0.0.1:32768"));
}

/// Reads a request up to the end of its headers.
async fn read_request_head(stream: &mut UnixStream) -> std::io::Result<()> {
    let mut request = Vec::new();
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        let mut chunk = [0; 1024];
        let count = stream.read(&mut chunk).await?;
        if count == 0 {
            break;
        }
        request.extend_from_slice(chunk.get(..count).unwrap_or_default());
    }
    Ok(())
}

/// A complete reply with `status` and `body`, after which the daemon closes the connection.
fn whole_reply(status: &str, body: &serde_json::Value) -> String {
    let body = body.to_string();
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Runs `call` against a daemon that answers its one request with `status` and a JSON body carrying `message`.
async fn answered_with<T, F, Fut>(status: &str, message: &str, call: F) -> Result<T, Box<dyn std::error::Error>>
where
    F: FnOnce(BollardEngine) -> Fut,
    Fut: std::future::Future<Output = T>,
{
    answered_with_body(status, serde_json::json!({ "message": message }), call).await
}

/// Runs `call` against a daemon that answers its one request with `status` and `body`.
async fn answered_with_body<T, F, Fut>(
    status: &str,
    body: serde_json::Value,
    call: F,
) -> Result<T, Box<dyn std::error::Error>>
where
    F: FnOnce(BollardEngine) -> Fut,
    Fut: std::future::Future<Output = T>,
{
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("docker.sock");
    let listener = UnixListener::bind(&socket)?;
    let engine = BollardEngine::connect_unix(socket)?;
    let reply = whole_reply(status, &body);
    let daemon = async {
        let (mut stream, _) = listener.accept().await?;
        read_request_head(&mut stream).await?;
        stream.write_all(reply.as_bytes()).await?;
        stream.shutdown().await
    };
    let (answer, served) = tokio::join!(call(engine), daemon);
    served?;
    Ok(answer)
}

#[tokio::test]
async fn the_guest_is_the_daemon_platform_in_docker_and_podman_spelling() -> Result<(), Box<dyn std::error::Error>> {
    let arm64 = Some(GuestRuntime::native_linux(GuestArchitecture::Arm64));
    let amd64 = Some(GuestRuntime::native_linux(GuestArchitecture::Amd64));
    for (info, expected) in [
        (serde_json::json!({"OSType": "linux", "Architecture": "aarch64"}), arm64),
        (serde_json::json!({"OSType": "linux", "Architecture": "arm64"}), arm64),
        (serde_json::json!({"OSType": "linux", "Architecture": "x86_64"}), amd64),
        (serde_json::json!({"OSType": "linux", "Architecture": "amd64"}), amd64),
        (serde_json::json!({"OSType": "linux", "Architecture": "riscv64"}), None),
        (serde_json::json!({"OSType": "windows", "Architecture": "x86_64"}), None),
        (serde_json::json!({}), None),
    ] {
        let guest = answered_with_body("200 OK", info.clone(), |engine| async move { engine.guest().await }).await??;
        assert_eq!(guest, expected, "{info}");
    }
    Ok(())
}

/// Kills a container through a daemon that answers the request with `status`.
async fn kill_answered_with(status: &str) -> Result<Result<(), DockerError>, Box<dyn std::error::Error>> {
    answered_with(status, "daemon answer", |engine| async move { engine.kill("c1").await }).await
}

async fn cpu_probe_answered_with(
    status: &str,
    message: &str,
) -> Result<Result<bool, DockerError>, Box<dyn std::error::Error>> {
    answered_with(
        status,
        message,
        |engine| async move { engine.enforces_cpu_limit().await },
    )
    .await
}

#[tokio::test]
async fn a_daemon_that_only_misses_the_probe_image_enforces_cpu_limits() -> Result<(), Box<dyn std::error::Error>> {
    assert!(cpu_probe_answered_with("404 Not Found", "No such image: cpu-limit-probe.invalid/absent:none").await??);
    Ok(())
}

#[tokio::test]
async fn a_daemon_that_refuses_nano_cpus_does_not_enforce_cpu_limits() -> Result<(), Box<dyn std::error::Error>> {
    let message =
        "NanoCPUs can not be set, as your kernel does not support CPU CFS scheduler or the cgroup is not mounted";
    assert!(!cpu_probe_answered_with("400 Bad Request", message).await??);
    Ok(())
}

#[tokio::test]
async fn any_other_probe_refusal_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
    let probed = cpu_probe_answered_with("500 Internal Server Error", "daemon broke").await?;
    assert!(matches!(
        probed,
        Err(DockerError::Api {
            operation: "probe CPU limit support",
            ..
        })
    ));
    Ok(())
}

#[tokio::test]
async fn killing_a_container_that_is_gone_or_not_running_succeeds() -> Result<(), Box<dyn std::error::Error>> {
    kill_answered_with("404 Not Found").await??;
    kill_answered_with("409 Conflict").await??;
    Ok(())
}

/// Podman's `kill` waits for a SIGKILLed container to stop by looking it up again; a container that removed itself
/// in between fails that lookup with a 500.
#[tokio::test]
async fn killing_a_container_that_removed_itself_during_the_kill_succeeds() -> Result<(), Box<dyn std::error::Error>> {
    answered_with(
        "500 Internal Server Error",
        r#"no container with name or ID "c1" found: no such container"#,
        |engine| async move { engine.kill("c1").await },
    )
    .await??;
    Ok(())
}

#[tokio::test]
async fn a_kill_the_daemon_could_not_run_fails() -> Result<(), Box<dyn std::error::Error>> {
    let killed = kill_answered_with("500 Internal Server Error").await?;
    assert!(matches!(
        killed,
        Err(DockerError::Api {
            operation: "kill_container",
            ..
        })
    ));
    Ok(())
}

#[test]
fn a_tied_container_joins_the_pid_namespace_of_its_lifeline() {
    let mut config = BollardEngine::container_config(&spec(), true);
    assert_eq!(
        config.host_config.as_ref().and_then(|host| host.pid_mode.as_deref()),
        None
    );
    lifeline(LifelineTie::SharedPidNamespace).tie(&mut config, LifelineTie::SharedPidNamespace);
    let host = config.host_config.clone().unwrap_or_default();
    assert_eq!(host.pid_mode.as_deref(), Some("container:lifeline-1"));
    assert_eq!(host.auto_remove, Some(true));
    assert_lifeline_label(&config);
}

/// A restore target, or any container of a worker whose warm pool is on, keeps its own PID namespace and carries
/// only the label, so the next test process removes it once the lifeline ends.
#[test]
fn a_container_that_cannot_share_the_namespace_carries_only_the_lifeline_label() {
    for (engine, container) in [
        (LifelineTie::SharedPidNamespace, LifelineTie::LabelOnly),
        (LifelineTie::LabelOnly, LifelineTie::SharedPidNamespace),
    ] {
        let mut config = BollardEngine::container_config(&spec(), true);
        lifeline(engine).tie(&mut config, container);
        assert_eq!(
            config.host_config.as_ref().and_then(|host| host.pid_mode.as_deref()),
            None
        );
        assert_lifeline_label(&config);
    }
}

fn lifeline(tie: LifelineTie) -> TestLifeline {
    TestLifeline {
        container: "lifeline-1".to_owned(),
        tie,
    }
}

fn assert_lifeline_label(config: &bollard::models::ContainerCreateBody) {
    assert_eq!(
        config
            .labels
            .as_ref()
            .and_then(|labels| labels.get(trogon_std::docker::TEST_LIFELINE_LABEL))
            .map(String::as_str),
        Some("lifeline-1")
    );
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_stalls_mid_body_fails_naming_the_call() {
    let first = futures::stream::iter([Ok(Bytes::from_static(b"head"))]);
    let stalled = first.chain(futures::stream::pending());
    let idle = Duration::from_secs(120);

    let result = tokio::time::timeout(idle * 2, collect_stream(stalled, "export_container stream", idle)).await;

    assert!(
        matches!(result, Ok(Err(DockerError::StreamStalled { operation: "export_container stream", idle: waited })) if waited == idle),
        "{result:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_stream_collects_every_chunk_until_it_ends() {
    let chunks = futures::stream::iter([Ok(Bytes::from_static(b"a")), Ok(Bytes::from_static(b"b"))]);

    let result = collect_stream(chunks, "export_container stream", Duration::from_secs(1)).await;

    assert_eq!(result.ok(), Some(b"ab".to_vec()));
}

/// Runs `call` against a daemon that sends each reply in turn, one per connection, and then nothing more, holding
/// the last connection open. The engine's idle deadline is one second.
async fn stalled_after<T, F, Fut>(replies: Vec<String>, call: F) -> Result<T, Box<dyn std::error::Error>>
where
    F: FnOnce(BollardEngine) -> Fut,
    Fut: std::future::Future<Output = T>,
{
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("docker.sock");
    let listener = UnixListener::bind(&socket)?;
    let mut engine = BollardEngine::connect_unix(socket)?;
    engine.client.set_timeout(Duration::from_secs(1));
    let daemon = tokio::spawn(async move {
        let mut open = Vec::new();
        for reply in replies {
            let (mut stream, _) = listener.accept().await?;
            read_request_head(&mut stream).await?;
            stream.write_all(reply.as_bytes()).await?;
            open.push(stream);
        }
        std::future::pending::<std::io::Result<()>>().await
    });
    let result = tokio::time::timeout(Duration::from_secs(20), call(engine)).await;
    daemon.abort();
    Ok(result?)
}

/// A `200` whose chunked body sends one progress line and never ends.
fn one_progress_line() -> String {
    let line = "{\"status\":\"working\"}\n";
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{line}\r\n",
        line.len()
    )
}

#[tokio::test]
async fn a_pull_that_stalls_mid_body_fails_naming_the_pull() -> Result<(), Box<dyn std::error::Error>> {
    let missing = whole_reply("404 Not Found", &serde_json::json!({}));
    let result = stalled_after(vec![missing, one_progress_line()], |engine| async move {
        engine.ensure_image("img:1").await
    })
    .await?;

    assert!(
        matches!(
            result,
            Err(DockerError::StreamStalled {
                operation: "create_image pull",
                ..
            })
        ),
        "{result:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_missing_content_identity_fails_without_asking_a_registry_to_pull() -> Result<(), Box<dyn std::error::Error>>
{
    let missing = whole_reply("404 Not Found", &serde_json::json!({}));
    let identity = format!("sha256:{}", "a".repeat(64));
    let requested = identity.clone();
    // Only the inspect is answered. A pull would open a second connection and stall until
    // the idle deadline, failing with StreamStalled instead of this refusal.
    let result = stalled_after(vec![missing], move |engine| async move {
        engine.ensure_image(&requested).await
    })
    .await?;

    assert!(
        matches!(result, Err(DockerError::LocalImageAbsent { ref image }) if image == &identity),
        "{result:?}"
    );
    Ok(())
}

#[tokio::test]
async fn an_import_that_stalls_mid_body_fails_naming_the_import() -> Result<(), Box<dyn std::error::Error>> {
    let result = stalled_after(vec![one_progress_line()], |engine| async move {
        engine.import_rootfs(b"tar", "repo", "tag").await
    })
    .await?;

    assert!(
        matches!(
            result,
            Err(DockerError::StreamStalled {
                operation: "create_image import stream",
                ..
            })
        ),
        "{result:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_reply_that_stalls_mid_body_fails_naming_the_call() -> Result<(), Box<dyn std::error::Error>> {
    let half_a_reply =
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n{\r\n";
    let result = stalled_after(vec![half_a_reply.to_string()], |engine| async move {
        engine.experimental_enabled().await
    })
    .await?;

    assert!(
        matches!(
            &result,
            Err(DockerError::Api { operation: "info", source: bollard::errors::Error::IOError { err } })
                if matches!(
                    err.get_ref().and_then(|cause| cause.downcast_ref()),
                    Some(DockerError::StreamStalled { operation: "info", .. })
                )
        ),
        "{result:?}"
    );
    Ok(())
}

fn conflict(message: &str) -> String {
    whole_reply("409 Conflict", &serde_json::json!({ "message": message }))
}

#[tokio::test]
async fn a_remove_waits_out_the_daemons_own_removal() -> Result<(), Box<dyn std::error::Error>> {
    let in_progress = conflict("removal of container c1 is already in progress");
    let gone = whole_reply("404 Not Found", &serde_json::json!({}));

    stalled_after(vec![in_progress.clone(), in_progress, gone], |engine| async move {
        engine.remove("c1").await
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn a_removal_that_never_ends_fails_the_remove() -> Result<(), Box<dyn std::error::Error>> {
    let in_progress = conflict("removal of container c1 is already in progress");

    let result = stalled_after(
        vec![in_progress; 100],
        |engine| async move { engine.remove("c1").await },
    )
    .await?;

    assert!(
        matches!(
            &result,
            Err(DockerError::Api {
                operation: "remove_container",
                source: bollard::errors::Error::DockerResponseServerError { status_code: 409, .. },
            })
        ),
        "{result:?}"
    );
    Ok(())
}

#[tokio::test]
async fn another_conflict_fails_the_remove_at_once() -> Result<(), Box<dyn std::error::Error>> {
    let result = stalled_after(vec![conflict("container is in use")], |engine| async move {
        engine.remove("c1").await
    })
    .await?;

    assert!(
        matches!(
            &result,
            Err(DockerError::Api {
                source: bollard::errors::Error::DockerResponseServerError { status_code: 409, .. },
                ..
            })
        ),
        "{result:?}"
    );
    Ok(())
}
