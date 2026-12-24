use std::process::Command;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use testcontainers_modules::testcontainers::{
    bollard::{
        Docker, body_full,
        errors::Error as DockerError,
        models::{ContainerCreateBody, NetworkCreateRequest},
        query_parameters::{
            CreateContainerOptions, RemoveContainerOptionsBuilder, StartContainerOptions,
            UploadToContainerOptionsBuilder,
        },
    },
    core::{
        WaitFor,
        client::{ClientError, docker_client_instance},
    },
};

use super::*;
use trogon_std::docker::TEST_LIFELINE_LABEL;
use trogon_std::env::ReadEnv;

#[test]
fn an_exhausted_address_pool_says_the_container_engine_is_out_of_networks() {
    let error = TestcontainersError::Client(ClientError::CreateNetwork(DockerError::DockerResponseServerError {
        status_code: 400,
        message: "failed to create a network: Docker responded with status code 400: all predefined address pools \
                  have been fully subnetted"
            .into(),
    }));
    let message = start_failure("start NATS testcontainer", 1, &error);
    assert!(message.contains("container engine out of networks"), "{message}");
    assert!(message.contains("attempts made: 1"), "{message}");
}

#[test]
fn a_startup_timeout_says_the_fixtures_budget_ran_out_not_that_the_broker_failed() {
    let message = start_failure(
        "start NATS testcontainer",
        1,
        &TestcontainersError::WaitContainer(WaitContainerError::StartupTimeout),
    );
    assert!(
        message.contains(&format!(
            "container startup timed out after {}s",
            START_TIMEOUT.as_secs()
        )),
        "{message}"
    );
    assert!(message.contains("not a product failure"), "{message}");
    let other = start_failure("start NATS testcontainer", 3, &TestcontainersError::other("no id"));
    assert!(!other.contains("timed out"), "{other}");
    assert!(other.contains("attempts made: 3"), "{other}");
}

#[tokio::test]
async fn every_fixture_request_gets_the_startup_budget_unless_it_chose_its_own() {
    let default = image(&NatsServerCmd::default());
    assert_eq!(
        default.startup_timeout(),
        None,
        "the budget is set where the request is started"
    );
    let tied = lifeline::tie(default, true).await;
    assert_eq!(tied.startup_timeout(), Some(START_TIMEOUT));
    let own = image(&NatsServerCmd::default()).with_startup_timeout(Duration::from_secs(60));
    assert_eq!(
        lifeline::tie(own, true).await.startup_timeout(),
        Some(Duration::from_secs(60))
    );
}

#[tokio::test]
async fn the_lifeline_starts_past_more_taken_ports_than_other_server_errors_get_attempts() {
    let mut held = Vec::new();
    for _ in 0..5 {
        held.push(failed_start::tests::taken_port().await);
    }
    let attempts = AtomicUsize::new(0);

    let container = lifeline::start_listener_container(|| {
        let request = lifeline::listener_request();
        match held.get(attempts.fetch_add(1, Ordering::Relaxed)) {
            Some((_, port)) => request.with_mapped_port(*port, lifeline::PORT.tcp()),
            None => request,
        }
    })
    .await;

    assert!(attempts.load(Ordering::Relaxed) > held.len());
    drop(container);
}

#[tokio::test]
async fn a_tied_container_starts_past_taken_ports() {
    let mut held = Vec::new();
    for _ in 0..5 {
        held.push(failed_start::tests::taken_port().await);
    }
    let attempts = AtomicUsize::new(0);

    let _container = start_tied(|| {
        let request = image(&NatsServerCmd::default());
        match held.get(attempts.fetch_add(1, Ordering::Relaxed)) {
            Some((_, port)) => request.with_mapped_port(*port, NATS_CLIENT_PORT.tcp()),
            None => request,
        }
    })
    .await
    .expect("start past the taken ports");

    assert!(attempts.load(Ordering::Relaxed) > held.len());
}

#[test]
fn default_jetstream_request_enables_failure_diagnostics() {
    let request = image(&NatsServerCmd::default().with_jetstream());
    assert!(FixtureDiagnostics::for_request(&request).is_some());
}

#[test]
fn readiness_probe_uses_client_defaults_and_strips_url_metadata() {
    assert_eq!(
        nats_probe_address("nats://127.0.0.1"),
        Some("127.0.0.1:4222".to_owned())
    );
    assert_eq!(
        nats_probe_address("nats://user:secret@[::1]:4333/#local"),
        Some("[::1]:4333".to_owned())
    );
    assert_eq!(
        nats_probe_address("127.0.0.1:4334?name=fixture"),
        Some("127.0.0.1:4334".to_owned())
    );
}

#[test]
fn readiness_probe_rejects_addresses_without_a_host() {
    assert_eq!(nats_probe_address("nats:///4222"), None);
}

#[tokio::test]
async fn a_config_file_server_reads_the_files_its_configuration_names() {
    let server = ConfigFileTestServer::start(
        "include \"extra/auth.conf\"\n",
        &[(
            "/etc/nats/extra/auth.conf",
            b"authorization { token: \"from-the-file\" }\n",
        )],
    )
    .await;

    assert!(async_nats::connect(server.address()).await.is_err());
    async_nats::ConnectOptions::with_token("from-the-file".to_owned())
        .connect(server.address())
        .await
        .expect("connect with the token from the included file");
}

#[tokio::test]
async fn a_config_file_server_publishes_the_monitoring_endpoint_its_configuration_opens() {
    let server = ConfigFileTestServer::start("http: 8222\n", &[]).await;

    let mut stream = TcpStream::connect(server.monitoring_address().await)
        .await
        .expect("connect to the monitoring endpoint");
    tokio::io::AsyncWriteExt::write_all(&mut stream, b"GET /healthz HTTP/1.0\r\n\r\n")
        .await
        .expect("send the health request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("read the health response");
    assert!(response.starts_with("HTTP/1.0 200"), "{response}");
}

// Fault injection needs the private, test-owned container handle. Public callers cannot
// change a fixture's filesystem or readiness conditions.
#[tokio::test]
async fn stream_create_evidence_survives_container_teardown() {
    let server = JetStreamTestServer::start().await;
    let id = server.0.container.id().to_owned();
    let files = tempfile::tempdir().unwrap();
    let directory = files.path().join("tmp/nats/jetstream/$G/streams");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("AUDIT"), []).unwrap();
    let archive = Command::new("tar")
        .args(["-cf", "-", "-C"])
        .arg(files.path())
        .arg("tmp")
        .output()
        .unwrap();
    assert!(archive.status.success());
    docker_client_instance()
        .await
        .unwrap()
        .upload_to_container(
            &id,
            Some(UploadToContainerOptionsBuilder::new().path("/").build()),
            body_full(archive.stdout.into()),
        )
        .await
        .unwrap();
    let error = server
        .jetstream()
        .await
        .create_stream(jetstream::stream::Config {
            name: "AUDIT".to_owned(),
            storage: jetstream::stream::StorageType::File,
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(
        matches!(error.kind(), jetstream::context::CreateStreamErrorKind::JetStream(ref error) if error.error_code().0 == 10049)
    );

    let evidence = server.failure_diagnostics().await;
    drop(server);
    assert_removed(&id).await;
    assert!(
        evidence.contains("storage directory is not a directory"),
        "missing underlying broker warning: {evidence}"
    );
    assert!(evidence.contains("AUDIT"));
    assert!(evidence.contains(&id));
    assert!(evidence.contains("size_rw"), "missing container size: {evidence}");
    eprintln!("retained-store-evidence:\n{evidence}");
}

#[test]
fn startup_evidence_survives_timeout_cleanup() {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "test_support::tests::startup_failure_child", "--nocapture"])
        .env("NATS_DIAGNOSTIC_FAILURE_CHILD", "1")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("Server is ready"),
        "missing broker readiness before cleanup: {stderr}"
    );
    assert!(
        stderr.contains("startup_timeout"),
        "missing typed startup outcome: {stderr}"
    );
    assert!(stderr.contains("nats:2.14.2"));
    assert!(stderr.contains("architecture"));
    assert!(stderr.contains("oom_killed"));
    assert!(stderr.contains("sha256:"));
    assert!(stderr.contains("connection_not_attempted"));
    // The last report is the attempt that reached the readiness timeout.
    let id = stderr
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("owned-container="))
        .unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(assert_removed(id));
    for line in stderr.lines().filter(|line| {
        line.starts_with("nats-fixture=") || line.starts_with("owned-container=") || line.starts_with("{\"fixture\":")
    }) {
        eprintln!("{line}");
    }
}

#[tokio::test]
async fn startup_failure_child() {
    if SystemEnv.var_os("NATS_DIAGNOSTIC_FAILURE_CHILD").is_none() {
        return;
    }
    // The request keeps testcontainers' 60-second budget instead of the fixtures' longer one, so the test does
    // not wait out the longer one. Only a Docker server error is retried, so the readiness timeout under test
    // still fails the first attempt that reaches it.
    TestServer::start_retrying(|| {
        Nats::default()
            .with_tag(ATOMIC_BATCH_NATS_IMAGE_TAG)
            .with_startup_timeout(Duration::from_secs(60))
            .with_cmd(&NatsServerCmd::default().with_jetstream())
            .with_log_consumer(|_: &testcontainers_modules::testcontainers::core::logs::LogFrame| {})
            .with_ready_conditions(vec![WaitFor::message_on_stderr(
                "deliberately unobserved readiness marker",
            )])
    })
    .await;
}

async fn assert_removed(id: &str) {
    assert!(id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let docker = docker_client_instance().await.unwrap();
    assert!(is_removed(&docker, id).await);
}

/// Only a 404 counts: Podman's reply about a container that is stopping is an error too, as bollard cannot decode it.
async fn is_removed(docker: &Docker, id: &str) -> bool {
    matches!(
        docker.inspect_container(id, None).await,
        Err(DockerError::DockerResponseServerError { status_code: 404, .. })
    )
}

#[test]
fn container_goes_when_its_test_process_aborts() {
    container_goes_when_its_test_process_ends("abort");
}

/// The watchdog fails on a tied container, so this also checks the process ends at all.
#[cfg(unix)]
#[test]
fn container_goes_when_its_test_process_is_terminated() {
    container_goes_when_its_test_process_ends("TERM");
}

fn container_goes_when_its_test_process_ends(how: &str) {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "test_support::tests::ending_child", "--nocapture"])
        .env("NATS_ENDING_CHILD", how)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success(), "the child outlived {how}: {stderr}");
    let id = stderr
        .lines()
        .find_map(|line| line.strip_prefix("ending-child-container="))
        .unwrap_or_else(|| panic!("the child never started its server: {stderr}"))
        .to_owned();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let docker = docker_client_instance().await.unwrap();
        while !is_removed(&docker, &id).await {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the container {id} outlived its test process ({how})"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert_removed(&id).await;
    });
}

/// Starts a server, then aborts or sends itself SIGTERM, so its drop never runs. The child outlives its test by
/// a minute unless the signal ends it.
#[tokio::test]
async fn ending_child() {
    let Some(how) = SystemEnv.var_os("NATS_ENDING_CHILD") else {
        return;
    };
    let server = CoreTestServer::start().await;
    eprintln!("ending-child-container={}", server.0.container.id());
    match how.to_str() {
        Some("abort") => std::process::abort(),
        Some("TERM") => {
            Command::new("kill")
                .args(["-TERM", &std::process::id().to_string()])
                .status()
                .unwrap();
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        _ => panic!("NATS_ENDING_CHILD must be abort or TERM"),
    }
}

#[tokio::test]
async fn a_publish_from_another_connection_reaches_a_subscription_that_was_confirmed() {
    const ROUNDS: usize = 300;
    let server = CoreTestServer::start().await;
    let subscriber = async_nats::connect(format!("nats://{}", server.address()))
        .await
        .expect("connect the subscriber");
    let publisher = async_nats::connect(format!("nats://{}", server.address()))
        .await
        .expect("connect the publisher");
    let mut lost = 0;
    for round in 0..ROUNDS {
        let subject = format!("barrier.round.{round}");
        let mut subscription = subscriber.subscribe(subject.clone()).await.expect("subscribe");
        confirm_subscribed(&subscriber).await.expect("confirm the subscription");
        publisher.publish(subject, "x".into()).await.expect("publish");
        publisher.flush().await.expect("flush the publisher");
        let delivered = tokio::time::timeout(Duration::from_secs(5), futures::StreamExt::next(&mut subscription)).await;
        if !matches!(delivered, Ok(Some(_))) {
            lost += 1;
        }
    }
    assert_eq!(
        lost, 0,
        "{lost} of {ROUNDS} messages published after a confirmed subscription were lost"
    );
}

#[tokio::test]
async fn a_fixture_network_carries_its_lifeline_label_and_goes_with_the_fixture() {
    let docker = docker_client_instance().await.expect("connect to the engine");
    let network = format!("nats-test-{}", uuid::Uuid::now_v7().simple());
    let server = JetStreamTestServer::start_on_network(&network).await;
    let inspected = docker
        .inspect_network(&network, None)
        .await
        .expect("inspect the fixture network");
    let owner = inspected
        .labels
        .as_ref()
        .and_then(|labels| labels.get(TEST_LIFELINE_LABEL))
        .map(String::as_str);
    assert_eq!(owner, Some(process_lifeline().await));
    drop(server);
    assert!(
        !failed_start::tests::has_network(&docker, &network).await,
        "network {network} was left behind"
    );
}

/// What a killed test process leaves behind: containers and networks labelled with a lifeline that no longer runs.
/// The reclaim removes those and keeps a live lifeline's containers and networks.
#[tokio::test]
async fn the_reclaim_removes_the_containers_of_ended_lifelines_only() {
    let docker = docker_client_instance().await.expect("connect to the engine");
    let live = process_lifeline().await;
    let ended = uuid::Uuid::new_v4().to_string();
    let orphan = reclaim_test_container(&docker, TEST_LIFELINE_LABEL, &ended, "sleep").await;
    let kept = reclaim_test_container(&docker, TEST_LIFELINE_LABEL, live, "sleep").await;

    lifeline::reclaim().await.expect("reclaim");

    let exists = async |id: &str| docker.inspect_container(id, None).await.is_ok();
    let (orphan_left, kept_left) = (exists(&orphan).await, exists(&kept).await);
    let _ = docker
        .remove_container(
            &kept,
            Some(RemoveContainerOptionsBuilder::default().force(true).build()),
        )
        .await;
    assert!(!orphan_left, "the container of an ended lifeline is still there");
    assert!(kept_left, "the reclaim removed a container of a live lifeline");
}

#[tokio::test]
async fn the_reclaim_removes_the_networks_of_ended_lifelines_only() {
    let docker = docker_client_instance().await.expect("connect to the engine");
    let live = process_lifeline().await;
    let ended = uuid::Uuid::new_v4().to_string();
    let ended_network = reclaim_test_network(&docker, &ended).await;
    let live_network = reclaim_test_network(&docker, live).await;

    lifeline::reclaim().await.expect("reclaim");

    let ended_left = failed_start::tests::has_network(&docker, &ended_network).await;
    let live_left = failed_start::tests::has_network(&docker, &live_network).await;
    if ended_left {
        let _ = docker.remove_network(&ended_network).await;
    }
    if live_left {
        docker
            .remove_network(&live_network)
            .await
            .expect("remove live test network");
    }
    assert!(!ended_left, "the network of an ended lifeline is still there");
    assert!(live_left, "the reclaim removed a network of a live lifeline");
}

async fn reclaim_test_network(docker: &Docker, owner: &str) -> String {
    let name = format!("nats-reclaim-test-{}", uuid::Uuid::new_v4().simple());
    docker
        .create_network(NetworkCreateRequest {
            name: name.clone(),
            labels: Some(HashMap::from([(TEST_LIFELINE_LABEL.to_owned(), owner.to_owned())])),
            ..Default::default()
        })
        .await
        .expect("create a reclaim test network");
    name
}

/// On rootless Podman a lifeline that ended before the containers tied to it stays behind. The value of its label
/// is this test's own, so the prune without an age touches no other process's lifeline.
#[tokio::test]
async fn an_ended_lifeline_is_pruned_once_it_is_old_enough() {
    let docker = docker_client_instance().await.expect("connect to the engine");
    let value = uuid::Uuid::new_v4().to_string();
    let label = format!("{}={value}", lifeline::LISTENER_LABEL);
    // Freeze the age cutoff before waiting for the prune slot, so the container is young against it however long
    // another prune holds the engine.
    let young_cutoff = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the system clock is after the Unix epoch")
        .as_secs()
        - 10 * 60;
    let ended = reclaim_test_container(&docker, lifeline::LISTENER_LABEL, &value, "true").await;
    let _ = futures::StreamExt::next(&mut docker.wait_container(&ended, None)).await;

    prune_after_others(&docker, &label, Some(&young_cutoff.to_string())).await;
    let young_left = !is_removed(&docker, &ended).await;
    prune_after_others(&docker, &label, None).await;

    assert_removed(&ended).await;
    assert!(young_left, "the prune removed a lifeline younger than its age limit");
}

/// Prunes once the engine has no other prune running. There is no deadline: that takes as long as the other prune does.
async fn prune_after_others(docker: &Docker, label: &str, age: Option<&str>) {
    let mut waiting = false;
    loop {
        match lifeline::prune_lifelines(docker, label, age).await {
            Err(error) if lifeline::prune_running(&error) => {
                if !waiting {
                    eprintln!("waiting for another prune to finish before pruning {label}");
                    waiting = true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            pruned => return pruned.expect("prune lifelines"),
        }
    }
}

fn undecodable(state: &str) -> DockerError {
    DockerError::JsonDataError {
        message: format!("unknown variant `{state}`, expected one of `running`, `exited` at line 1 column 1234"),
        column: 1234,
    }
}

#[test]
fn only_the_states_podman_reports_for_a_stopped_container_count_as_stopped() {
    assert!(lifeline::stopped(&undecodable("stopping")));
    assert!(lifeline::stopped(&undecodable("stopped")));
    assert!(!lifeline::stopped(&undecodable("initialized")));
    assert!(!lifeline::stopped(&DockerError::RequestTimeoutError));
}

#[test]
fn only_an_answer_about_the_container_itself_counts_it_as_gone() {
    let answered = |message: &str| DockerError::DockerResponseServerError {
        status_code: 500,
        message: message.to_owned(),
    };
    let missing = "no container with ID 4f0c found in database: no such container";
    assert!(lifeline::gone(&answered(missing), "4f0c"));
    assert!(!lifeline::gone(&answered(missing), "9a2b"));
    assert!(lifeline::gone(&answered("container not known"), "4f0c"));
    assert!(!lifeline::gone(&answered("database is locked"), "4f0c"));
}

#[tokio::test(start_paused = true)]
async fn an_engine_is_asked_again_until_a_stopping_container_settled() {
    let asked = std::cell::Cell::new(0);
    let reply = lifeline::settled(|| {
        asked.set(asked.get() + 1);
        std::future::ready(match asked.get() {
            1 => Err(undecodable("stopped")),
            _ => Ok("exited"),
        })
    })
    .await;
    assert_eq!((reply.unwrap(), asked.get()), ("exited", 2));

    let stuck = lifeline::settled(|| std::future::ready(Err::<(), _>(undecodable("stopped")))).await;
    assert!(matches!(stuck, Err(DockerError::JsonDataError { .. })), "{stuck:?}");
}

/// Starts a container carrying `key=value` that runs `entrypoint` (`sleep 300` or `true`).
async fn reclaim_test_container(docker: &Docker, key: &str, value: &str, entrypoint: &str) -> String {
    let body = ContainerCreateBody {
        image: Some(format!("nats:{NATS_IMAGE_TAG}")),
        entrypoint: Some(vec![entrypoint.to_owned()]),
        cmd: Some(vec!["300".to_owned()]),
        labels: Some(HashMap::from([(key.to_owned(), value.to_owned())])),
        ..Default::default()
    };
    let id = docker
        .create_container(None::<CreateContainerOptions>, body)
        .await
        .expect("create a reclaim test container")
        .id;
    docker
        .start_container(&id, None::<StartContainerOptions>)
        .await
        .expect("start a reclaim test container");
    id
}
