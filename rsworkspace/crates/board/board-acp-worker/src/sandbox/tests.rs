use tokio::net::TcpListener;
use trogon_sandbox_contract::NetworkPolicy;

use super::*;

fn settings() -> SandboxSettings {
    SandboxSettings {
        tenant: TenantId::new("agents").unwrap(),
        program: "/usr/local/bin/board-acp-lease-agent".into(),
        port: 7400,
        repo_url: "https://example.com/repo.git".into(),
        default_sha: "HEAD".into(),
        env: BTreeMap::from([("TROGONAI_AGENT_PROVIDER".to_owned(), "local".to_owned())]),
        network: NetworkPolicy::DenyAll,
        cpu_seconds: NonZeroU32::new(60).unwrap(),
        memory_mib: NonZeroU32::new(512).unwrap(),
        ttl: Duration::from_secs(3600),
        start_timeout: Duration::from_secs(60),
        acp_host: "acp-host".into(),
        bridge: "/opt/board-acp-worker".into(),
        acp_prefix: "agents".into(),
        policy: PermissionPolicy::Deny,
    }
}

fn thread_labelled(labels: &[(&str, &str)]) -> api::Thread {
    api::Thread {
        thread_id: "thr_1".into(),
        task: api::Task {
            id: "tsk_1".into(),
            thread_id: "thr_1".into(),
            ..Default::default()
        }
        .into(),
        messages: vec![api::Message {
            labels: labels
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn clone_sha(request: &LeaseRequest) -> &str {
    match request.spec.workspace() {
        WorkspaceSource::Clone { sha, .. } => sha,
        other => panic!("expected a clone, got {other:?}"),
    }
}

#[test]
fn the_checkout_follows_the_tasks_sha_label() {
    let request = lease_request(&settings(), "key-1", &thread_labelled(&[("sha", "0542ed899")])).unwrap();
    assert_eq!(clone_sha(&request), "0542ed899");
}

#[test]
fn a_task_without_a_sha_label_gets_the_default_commit() {
    for labels in [&[][..], &[("sha", "  ")][..], &[("repo", "trogonai")][..]] {
        let request = lease_request(&settings(), "key-1", &thread_labelled(labels)).unwrap();
        assert_eq!(clone_sha(&request), "HEAD");
    }
}

#[test]
fn the_lease_exposes_the_agent_port_and_denies_the_network() {
    let request = lease_request(&settings(), "board-acp-worker-tsk_1-3", &thread_labelled(&[])).unwrap();
    assert_eq!(request.idempotency_key.as_str(), "board-acp-worker-tsk_1-3");
    assert_eq!(request.provider_pref, [ProviderKind::Subprocess]);
    assert_eq!(request.ttl_seconds, 3600);
    let spec = &request.spec;
    assert_eq!(
        spec.exposed_ports().iter().map(|port| port.get()).collect::<Vec<_>>(),
        [7400]
    );
    assert_eq!(spec.network_policy(), Some(&NetworkPolicy::DenyAll));
    assert_eq!(spec.env().get(AGENT_PORT_ENV).map(String::as_str), Some("7400"));
    assert_eq!(
        spec.env().get("TROGONAI_AGENT_PROVIDER").map(String::as_str),
        Some("local")
    );
    match spec.workspace() {
        WorkspaceSource::Clone { url, .. } => assert_eq!(url, "https://example.com/repo.git"),
        other => panic!("expected a clone, got {other:?}"),
    }
}

#[test]
fn every_claim_of_a_task_names_its_lease_after_the_task() {
    let first = lease_request(&settings(), "board-acp-worker-tsk_1-1", &thread_labelled(&[])).unwrap();
    let next = lease_request(&settings(), "board-acp-worker-tsk_1-2", &thread_labelled(&[])).unwrap();
    assert_eq!(first.name.as_ref().map(|name| name.as_str()), Some("board-task-tsk_1"));
    assert_eq!(
        first.name, next.name,
        "the next claim would not get the lost claim's sandbox"
    );
}

#[test]
fn each_task_gets_its_own_prefix_under_the_base() {
    let first = task_prefix("agents");
    let second = task_prefix("agents");
    assert!(first.starts_with("agents.task-"));
    assert_ne!(first, second);
    AcpPrefix::new(first).unwrap();
}

#[test]
fn a_base_prefix_too_long_for_the_task_suffix_is_refused() {
    check_task_prefix("agents").unwrap();
    let longest = "a".repeat(128);
    AcpPrefix::new(longest.clone()).unwrap();
    assert!(check_task_prefix(&longest).is_err());
}

#[tokio::test]
async fn a_grant_that_finishes_after_the_claim_is_lost_is_handed_back() {
    let grant = async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        Ok::<_, anyhow::Error>(7)
    };
    tokio::pin!(grant);
    let (held, abandoned) = finish_abandoned(grant, Err(anyhow::anyhow!("claim no longer held"))).await;
    assert!(held.is_err());
    assert_eq!(abandoned, Some(7));
}

#[tokio::test]
async fn a_grant_that_finished_under_the_claim_is_not_awaited_again() {
    let grant = std::future::pending::<Result<u32>>();
    tokio::pin!(grant);
    let (held, abandoned) = finish_abandoned(grant, Ok(Some(Ok(7)))).await;
    assert_eq!(held.unwrap().unwrap().unwrap(), 7);
    assert_eq!(abandoned, None);
}

#[test]
fn acp_host_runs_this_binary_as_the_bridge() {
    let launch = agent_launch(Path::new("/opt/my dir/board-acp-worker"), "127.0.0.1:4242").unwrap();
    let launch: AgentLaunch = serde_json::from_str(&launch).unwrap();
    assert_eq!(
        launch,
        AgentLaunch {
            command: "/opt/my dir/board-acp-worker".into(),
            args: vec![STDIO_BRIDGE_FLAG.into(), "127.0.0.1:4242".into()],
        }
    );
}

#[test]
fn a_forwarded_endpoint_loses_its_scheme() {
    assert_eq!(forwarded_address("127.0.0.1:4242"), "127.0.0.1:4242");
    assert_eq!(forwarded_address("tcp://127.0.0.1:4242"), "127.0.0.1:4242");
    assert_eq!(forwarded_address("http://127.0.0.1:4242/"), "127.0.0.1:4242");
}

#[tokio::test]
async fn a_listener_that_holds_the_connection_answers() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (_held, _) = listener.accept().await.unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    });
    assert!(answers(&address).await);
}

#[tokio::test]
async fn a_forward_that_closes_at_once_does_not_answer() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            drop(stream);
        }
    });
    assert!(!answers(&address).await);
}

#[tokio::test]
async fn nothing_listening_does_not_answer() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    drop(listener);
    assert!(!answers(&address).await);
}

#[test]
fn the_lease_carries_the_configured_network_policy() {
    let network: NetworkPolicy = serde_json::from_value(serde_json::json!({
        "user_defined": {
            "rules": [{ "domain": "models.example.com", "action": "pass_through" }],
            "allow_ranges": [],
            "deny_ranges": [],
        }
    }))
    .unwrap();
    let settings = SandboxSettings {
        network: network.clone(),
        ..settings()
    };
    let request = lease_request(&settings, "key-1", &thread_labelled(&[])).unwrap();
    assert_eq!(request.spec.network_policy(), Some(&network));
}

fn run_one_sandboxed_size<'a, F: Future + 'a>(
    _: impl FnOnce(&'a BoardClient, &'a SandboxRuntime, &'a WorkerSettings, &'a CancellationToken) -> F,
) -> usize {
    std::mem::size_of::<F>()
}

#[test]
fn the_sandboxed_worker_futures_stay_small_on_the_stack() {
    let sizes = [
        (
            "run_one_sandboxed",
            run_one_sandboxed_size(|board, runtime, settings, stop| run_one_sandboxed(board, runtime, settings, stop)),
        ),
        (
            "run_sandboxed",
            run_one_sandboxed_size(|board, runtime, settings, stop| run_sandboxed(board, runtime, settings, stop)),
        ),
    ];
    for (name, bytes) in sizes {
        assert!(
            bytes < crate::constants::ENTRY_FUTURE_LIMIT,
            "{name} future is {bytes} bytes"
        );
    }
}
