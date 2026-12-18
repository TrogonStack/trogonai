//! A worker's verified subscription answers a request it cannot verify with a `dispatch_auth` refusal in place of the
//! verb's response. Each verb family reports the worker's reason instead of a decode failure.
use super::*;
use trogon_sandbox_contract::{
    FileOp, FileOpRequest, GuestPreviewRequest, NativeSnapshotDeleteRequest, NativeSnapshotDeleteResponse,
    NativeSnapshotId, NativeSnapshotRef, PreviewHttpResult, ReadFileRequest, WriteFilesRequest,
};

fn refused(verb: &str) -> LeaseError {
    LeaseError::Backend {
        message: format!("worker refused {verb} (dispatch_auth): request is not signed"),
    }
}

/// A core with one running lease whose worker refuses every request.
async fn refusing_core() -> anyhow::Result<(BrokerCore, LeaseId)> {
    let core = make_core(Bytes::from_static(DISPATCH_AUTH_REFUSAL.as_bytes()))?;
    let lease_id = running_lease_in(&core, &TenantId::new("test-tenant")?, "lease-under-test").await?;
    Ok((core, lease_id))
}

#[tokio::test]
async fn refused_file_verbs_report_the_workers_reason() -> TestResult {
    let (core, lease_id) = refusing_core().await?;

    let written = core
        .handle_write_files(WriteFilesRequest {
            lease_id: lease_id.clone(),
            files: vec![trogon_sandbox_contract::SandboxFileWrite {
                path: "/workspace/a".into(),
                content: b"a".to_vec(),
                mode: None,
            }],
            as_user: None,
        })
        .await;
    assert_eq!(written, WriteFilesResponse::Denied(refused("write_files")));

    let read = core
        .handle_read_file(ReadFileRequest {
            lease_id: lease_id.clone(),
            path: "/workspace/a".into(),
            as_user: None,
        })
        .await;
    assert_eq!(read, ReadFileResponse::Denied(refused("read_file")));

    let op = core
        .handle_file_op(FileOpRequest {
            lease_id,
            op: FileOp::Stat {
                path: "/workspace".into(),
            },
            as_user: None,
        })
        .await;
    assert_eq!(op, FileOpResponse::Denied(refused("file_op")));
    Ok(())
}

#[tokio::test]
async fn a_refused_command_reports_the_workers_reason() -> TestResult {
    let (core, lease_id) = refusing_core().await?;

    let response = core.handle_run_command(base_run_request(lease_id, &["true"])).await;

    assert_eq!(response, RunCommandResponse::Denied(refused("run_command")));
    Ok(())
}

#[tokio::test]
async fn refused_terminal_verbs_report_the_workers_reason() -> TestResult {
    let (core, lease_id) = refusing_core().await?;

    let response = core
        .handle_write_stdin(write_stdin_request(&lease_id, b"hi", false)?)
        .await;

    assert_eq!(response, WriteStdinResponse::Denied(refused("write_stdin")));
    Ok(())
}

#[tokio::test]
async fn a_refused_pause_stays_pending_with_the_workers_reason() -> TestResult {
    let (core, lease_id) = refusing_core().await?;

    let response = core
        .handle_pause_lease(PauseLeaseRequest {
            tenant: TenantId::new("test-tenant")?,
            lease_id,
            max_paused_seconds: None,
            operation_id: None,
        })
        .await;

    // The freeze outcome is unknown, so the pause is reported as pending, with the reason the worker gave.
    assert!(
        format!("{response:?}").contains("worker refused freeze (dispatch_auth): request is not signed"),
        "{response:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_refused_native_snapshot_delete_reports_the_workers_reason_and_keeps_the_snapshot() -> TestResult {
    let store = Arc::new(crate::native_snapshot::InMemoryNativeSnapshotStore::new());
    let core =
        make_core(Bytes::from_static(DISPATCH_AUTH_REFUSAL.as_bytes()))?.with_native_snapshot_store(store.clone());
    let tenant = TenantId::new("owner")?;
    let reference = NativeSnapshotRef {
        provider: ProviderKind::E2b,
        id: NativeSnapshotId::new("opaque-capture")?,
        expires_at: None,
    };
    crate::native_snapshot::NativeSnapshotStore::record(store.as_ref(), &tenant, &reference).await?;

    let response = core
        .handle_native_snapshot_delete(NativeSnapshotDeleteRequest { tenant, reference })
        .await;

    let NativeSnapshotDeleteResponse::Denied(LeaseError::Backend { message }) = response else {
        return Err(format!("expected a backend denial, got {response:?}").into());
    };
    // The refusal is already a backend error: its reason follows the context once, without a second prefix.
    assert_eq!(
        message,
        "native snapshot deletion remains unconfirmed: worker refused native_snapshot_delete (dispatch_auth): request \
         is not signed"
    );
    Ok(())
}

#[tokio::test]
async fn a_refused_preview_reports_the_workers_reason() -> TestResult {
    let core = make_core(Bytes::from_static(DISPATCH_AUTH_REFUSAL.as_bytes()))?;
    let lease_id = LeaseId::new("preview-lease");
    let port = trogon_sandbox_contract::Port::new(8080)?;
    let mut record = running_source_record(&TenantId::new("test-tenant")?, &lease_id)?;
    record.provider = ProviderKind::DarwinVm;
    record.spec = with_spec_parts(record.spec, |parts| parts.exposed_ports = vec![port])?;
    core.active_leases.put(&record).await?;

    let response = core
        .handle_preview_http(GuestPreviewRequest {
            lease_id,
            port,
            method: "GET".into(),
            path_and_query: "/".into(),
            headers: Vec::new(),
            body: Vec::new(),
        })
        .await;

    // `PreviewHttpResult` has no `Debug` (it can carry a guest's body), so compare without printing it.
    assert!(
        matches!(&response, PreviewHttpResult::Denied(error) if *error == refused("preview_http")),
        "the refusal must reach the caller as a denial with the worker's reason"
    );
    Ok(())
}

/// Answers every request with a refusal and counts the `run_command` dispatches.
#[derive(Default)]
struct CountingRefusalBus {
    commands: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl crate::bus::BrokerBus for CountingRefusalBus {
    async fn request(&self, subject: &str, _payload: Bytes) -> anyhow::Result<Bytes> {
        if subject.contains(".run_command.") {
            self.commands.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(Bytes::from_static(DISPATCH_AUTH_REFUSAL.as_bytes()))
    }

    async fn publish(&self, _subject: &str, _payload: Bytes) -> anyhow::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_refused_keyed_command_keeps_its_launch_key_and_is_not_redispatched() -> TestResult {
    // `run_command` goes to every worker of the provider, and each verifies on its own: a refusal from one worker does
    // not prove the lease's owner did not run the command, so the key must keep answering with the refusal.
    let bus = Arc::new(CountingRefusalBus::default());
    let core = make_core_with_bus(bus.clone())?;
    let lease_id = running_lease_in(&core, &TenantId::new("test-tenant")?, "keyed-lease").await?;

    let first = core.handle_run_command(keyed_command(&lease_id, "launch-1")?).await;
    let retry = core.handle_run_command(keyed_command(&lease_id, "launch-1")?).await;

    assert_eq!(first, RunCommandResponse::Denied(refused("run_command")));
    assert_eq!(retry, first, "the retry replays the recorded refusal");
    assert_eq!(bus.commands.load(std::sync::atomic::Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn refused_user_and_group_verbs_report_the_workers_reason() -> TestResult {
    let (core, lease_id) = core_with_isolation_flags(Bytes::from_static(DISPATCH_AUTH_REFUSAL.as_bytes()), |i| {
        i.supports_sandbox_groups = CapabilitySupport::Supported
    })
    .await?;
    let username = trogon_sandbox_contract::SandboxUserName::new("dev-user")?;
    let groupname = trogon_sandbox_contract::SandboxGroupName::new("dev")?;

    let user = core
        .handle_create_user(CreateSandboxUserRequest {
            lease_id: lease_id.clone(),
            username: username.clone(),
        })
        .await;
    assert_eq!(user, CreateSandboxUserResponse::Denied(refused("create_user")));

    let group = core
        .handle_create_group(CreateSandboxGroupRequest {
            lease_id: lease_id.clone(),
            groupname: groupname.clone(),
        })
        .await;
    assert_eq!(group, CreateSandboxGroupResponse::Denied(refused("create_group")));

    let membership = core
        .handle_modify_group_membership(ModifyGroupMembershipRequest {
            lease_id,
            username,
            groupname,
            action: trogon_sandbox_contract::GroupMembershipAction::Add,
        })
        .await;
    assert_eq!(
        membership,
        ModifyGroupMembershipResponse::Denied(refused("modify_group_membership"))
    );
    Ok(())
}

#[tokio::test]
async fn a_refused_named_purge_reports_the_workers_reason() -> TestResult {
    let core = make_core_with_bus(Arc::new(PurgeNamedBus {
        lease_response: mock_provider_response()?,
        purge_response: Bytes::from_static(DISPATCH_AUTH_REFUSAL.as_bytes()),
    }))?;

    let response = core
        .handle_delete_named_sandbox(DeleteNamedSandboxRequest {
            tenant: TenantId::new("test-tenant")?,
            name: LeaseName::new("workspace")?,
        })
        .await;

    assert_eq!(response, DeleteNamedSandboxResponse::Denied(refused("purge_named")));
    Ok(())
}

#[tokio::test]
async fn a_refused_running_checkpoint_reports_the_workers_reason() -> TestResult {
    let tenant = TenantId::new("test-tenant")?;
    let lease_id = LeaseId::new("lease-source");
    let core = make_core_with_bus(Arc::new(RoutingBus {
        checkpoint_response: Bytes::from_static(DISPATCH_AUTH_REFUSAL.as_bytes()),
        dispatch_response: mock_provider_response()?,
    }))?;
    core.active_leases
        .put(&running_source_record(&tenant, &lease_id)?)
        .await?;

    let response = core
        .handle_snapshot_lease(SnapshotLeaseRequest {
            accept_native: false.into(),
            tenant,
            lease_id,
        })
        .await;

    assert_eq!(response, SnapshotLeaseResponse::Denied(refused("checkpoint_running")));
    Ok(())
}

#[tokio::test]
async fn a_refused_gauge_read_still_reports_the_counters() -> TestResult {
    let mut core = CoreParts {
        worker_registry: gauge_registry(true).await?,
        ..CoreParts::new(Arc::new(MockBus {
            provider_response: Bytes::from_static(DISPATCH_AUTH_REFUSAL.as_bytes()),
        }))
    }
    .build()?;
    core = core.with_usage_store(Arc::new(InMemoryLeaseUsageStore::new()));
    let tenant = TenantId::new("test-tenant")?;
    let lease_id = running_lease_in(&core, &tenant, "gauged-lease").await?;

    let usage = usage_of(
        core.handle_get_lease_usage(GetLeaseUsageRequest { tenant, lease_id })
            .await,
    )?;

    // Gauges are best effort: a refusal leaves them absent, like any other failed read.
    assert_eq!(usage.gauges, None);
    Ok(())
}

#[test]
fn only_a_dispatch_auth_refusal_is_reported_as_one() {
    let refusal = decode_worker_reply::<WriteFilesResponse>("write_files", DISPATCH_AUTH_REFUSAL.as_bytes());
    assert_eq!(refusal, Err(refused("write_files")));

    // Another `error` field is not a refusal: it fails to decode as the verb's response, as before.
    let other = decode_worker_reply::<WriteFilesResponse>("write_files", br#"{"error":"boom","message":"x"}"#);
    assert!(
        matches!(&other, Err(LeaseError::Backend { message }) if message.starts_with("write_files reply decode failed")),
        "{other:?}"
    );
}
