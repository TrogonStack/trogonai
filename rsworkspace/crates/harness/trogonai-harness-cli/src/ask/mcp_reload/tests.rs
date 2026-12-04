//! Unit tests for the `ask::mcp_reload` module.

use super::*;
use crate::ask::mcp_bridge::AskMcpLease;
use std::sync::atomic::Ordering;
use trogonai_harness_host::NoSecretStore;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, MemoryFileSystem, OfflineTransport};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_mcp::server_runtime::catalog::McpServerConfig;

fn seams_and_host() -> (AskMcpSeams, ReloadHost) {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let seams = AskMcpSeams::new(
        MemoryPrivateDir::new(),
        Arc::new(OfflineTransport),
        Arc::new(NoSecretStore),
        clock.clone(),
        timer.clone(),
        Arc::new(FixedEntropy::zeroed()),
        "test",
    );
    let host = ReloadHost {
        attach: Arc::clone(&seams.attach),
        authorizer: seams.authorizer.clone(),
        credentials: seams.credentials.clone(),
        credential_budget: seams.credential_budget,
        limits: seams.limits,
        app_version: seams.app_version.clone(),
        http: Arc::clone(&seams.http),
        clock,
        timer,
        environment: Arc::new(trogonai_harness_host::NoEnvironment),
        tracer: Arc::new(Tracer::disabled()),
        cancel: CancelToken::new(),
        host: trogonai_harness_host::memory::memory_host(MemoryFileSystem::new()),
        wake_ui: Arc::new(|| {}),
    };
    (seams, host)
}

#[test]
fn refusing_a_worker_retains_the_pending_predecessor_retirement_barrier() {
    let (_, host) = seams_and_host();
    let (send, receive) = mpsc::channel();
    let identity = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default()).identity();
    let job = spawn_job_using(
        Some(receive),
        Some(McpServer::configured(McpServerConfig::default())),
        identity,
        host,
        |_| Err(std::io::Error::other("worker unavailable")),
    )
    .unwrap();
    assert!(
        send.send(None).is_ok(),
        "a successor must still await its predecessor after worker refusal"
    );
    assert!(job.delivery.take().is_none(), "retirement has not run yet");
}

#[test]
fn refusing_a_reload_thread_publishes_failed_health_instead_of_losing_the_job() {
    let (_, host) = seams_and_host();
    let server = McpServer::configured(McpServerConfig::default());
    let id = server.authority.id();
    let identity = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default()).identity();
    let job = spawn_job_using(None, Some(server), identity, host, |_| {
        Err(std::io::Error::other("worker unavailable"))
    })
    .expect("worker refusal must still produce a consumable failed outcome");
    let outcome = job.delivery.take().expect("the refusal is immediately ready");
    assert!(outcome.failed);
    assert_eq!(outcome.server.unwrap().authority.id(), id);
}

#[test]
fn a_failed_startup_worker_leaves_failed_health_instead_of_a_connecting_placeholder() {
    let (seams, host) = seams_and_host();
    let mut server = McpServer::configured(McpServerConfig {
        name: "failed-worker".to_owned(),
        required: true,
        ..McpServerConfig::default()
    });
    server.connecting = true;
    let id = server.authority.id();
    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    runtime.servers.push(server);
    let owner = Arc::new(Mutex::new(Some(runtime)));
    let mut reloads = ReloadCoordinator::default();
    reloads.begin(&owner, None, host);
    reloads.owners[0].pending = None;
    reloads.owners[0].remove_runtime = false;
    let delivery = Arc::new(Delivery::new());
    delivery.complete(Outcome {
        server: None,
        failed: true,
    });
    reloads.owners[0].jobs.push(Job {
        authority: Some(id),
        delivery,
        join: None,
        cancel: CancelToken::new(),
        retry: None,
    });
    assert!(reloads.poll(&owner, &seams).unwrap().unwrap().failed);
    let guard = owner.lock().unwrap();
    let server = &guard.as_ref().unwrap().servers[0];
    assert!(!server.connecting, "a stopped worker cannot remain in flight forever");
    assert_eq!(server.state, ServerState::Failed);
}

#[test]
fn an_obsolete_worker_failure_cannot_warn_for_a_healthy_successor() {
    let (seams, host) = seams_and_host();
    let obsolete = McpServer::configured(McpServerConfig::default()).authority.id();
    let mut server = McpServer::configured(McpServerConfig {
        name: "healthy-successor".to_owned(),
        required: true,
        ..McpServerConfig::default()
    });
    server.state = ServerState::Ready;
    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    runtime.servers.push(server);
    let owner = Arc::new(Mutex::new(Some(runtime)));
    let mut reloads = ReloadCoordinator::default();
    reloads.begin(&owner, None, host);
    reloads.owners[0].pending = None;
    reloads.owners[0].remove_runtime = false;
    let delivery = Arc::new(Delivery::new());
    delivery.complete(Outcome {
        server: None,
        failed: true,
    });
    reloads.owners[0].jobs.push(Job {
        authority: Some(obsolete),
        delivery,
        join: None,
        cancel: CancelToken::new(),
        retry: None,
    });
    assert!(
        !reloads.poll(&owner, &seams).unwrap().unwrap().failed,
        "failure belongs to the withdrawn authority, not the latest reload"
    );
}

#[test]
fn a_late_retired_transport_is_drained_after_the_last_reload_completed() {
    let (seams, host) = seams_and_host();
    let owner = Arc::new(Mutex::new(Some(McpRuntime::new(
        trogonai_harness_mcp::elicitation::Capabilities::default(),
    ))));
    let mut reloads = ReloadCoordinator::default();
    reloads.begin(&owner, None, host);
    reloads.owners[0].pending = None;
    reloads.owners[0].active = false;
    seams.return_retired_server(McpServer::configured(McpServerConfig::default()));
    let _ = reloads.poll(&owner, &seams).unwrap();
    assert!(
        seams.take_retired_servers().is_empty(),
        "late concrete ownership must be drained even without another user reload"
    );
    for job in &mut reloads.owners[0].jobs {
        if let Some(join) = job.join.take() {
            join.join().unwrap();
        }
    }
}

#[test]
fn completed_startup_waits_for_the_whole_runtime_borrower_to_return() {
    let (seams, host) = seams_and_host();
    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    let mut ready = McpServer::configured(McpServerConfig {
        name: "arriving".to_owned(),
        ..McpServerConfig::default()
    });
    ready.state = ServerState::Ready;
    let id = ready.authority.id();
    let mut placeholder = ready.lease_placeholder();
    placeholder.leased = false;
    placeholder.connecting = true;
    runtime.servers.push(placeholder);
    let owner = Arc::new(Mutex::new(Some(runtime)));
    let mut reloads = ReloadCoordinator::default();
    reloads.begin(&owner, None, host);
    reloads.owners[0].pending = None;
    reloads.owners[0].remove_runtime = false;
    let delivery = Arc::new(Delivery::new());
    delivery.complete(Outcome {
        server: Some(ready),
        failed: false,
    });
    reloads.owners[0].jobs.push(Job {
        authority: Some(id),
        delivery,
        join: None,
        cancel: CancelToken::new(),
        retry: None,
    });
    let cancel = CancelToken::new();
    let borrowed = AskMcpLease::take(&owner, &seams, &cancel)
        .expect("the real adapter borrows the roster containing a connecting placeholder");
    assert!(
        reloads.poll(&owner, &seams).unwrap().is_none(),
        "temporary ownership must not consume a startup as obsolete"
    );
    drop(borrowed);
    assert!(reloads.poll(&owner, &seams).unwrap().is_some());
    let current = owner.lock().unwrap();
    let server = &current.as_ref().unwrap().servers[0];
    assert_eq!(server.authority.id(), id);
    assert_eq!(server.state, ServerState::Ready);
    assert!(!server.connecting);
    assert!(!server.authority.retiring().load(Ordering::Acquire));
}

#[test]
fn authentication_return_uses_its_authority_recipient_instead_of_name_history() {
    let (seams, host) = seams_and_host();
    let old = McpServer::configured(McpServerConfig {
        name: "authenticating".to_owned(),
        ..McpServerConfig::default()
    });
    let mut placeholder = old.lease_placeholder();
    placeholder.leased = false;
    placeholder.connecting = true;
    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    runtime.servers.push(placeholder);
    let owner = Arc::new(Mutex::new(Some(runtime)));
    seams.record_authority_lease(&owner, old.authority.clone());
    let mut reloads = ReloadCoordinator::default();
    reloads.begin(&owner, None, host);
    reloads.owners[0].last.insert(
        old.authority.id(),
        Arc::new(Delivery {
            state: Mutex::new(DeliveryState::Consumed),
            cleanup: None,
        }),
    );
    assert!(reloads.poll(&owner, &seams).unwrap().is_none());
    seams.return_retired_server(old);
    assert!(
        seams.take_retired_servers().is_empty(),
        "the concrete auth owner must hand directly to the waiting retirement job"
    );
    for job in &mut reloads.owners[0].jobs {
        if let Some(join) = job.join.take() {
            join.join().unwrap();
        }
    }
    assert!(reloads.poll(&owner, &seams).unwrap().is_some());
}
