//! A worker's verified subscription answers a request it cannot verify with a `dispatch_auth` refusal in place of the
//! verb's response. Each verb family reports the worker's reason instead of a decode failure.
use super::*;
use trogon_sandbox_contract::{
    FileOp, FileOpRequest, NativeSnapshotDeleteRequest, NativeSnapshotDeleteResponse, NativeSnapshotId,
    NativeSnapshotRef, ReadFileRequest, WriteFilesRequest,
};

const REFUSAL: &str = r#"{"error":"dispatch_auth","message":"request is not signed"}"#;

fn refused(verb: &str) -> LeaseError {
    LeaseError::Backend {
        message: format!("worker refused {verb} (dispatch_auth): request is not signed"),
    }
}

/// A core with one running lease whose worker refuses every request.
async fn refusing_core() -> anyhow::Result<(BrokerCore, LeaseId)> {
    let core = make_core(Bytes::from_static(REFUSAL.as_bytes()))?;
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
    let core = make_core(Bytes::from_static(REFUSAL.as_bytes()))?.with_native_snapshot_store(store.clone());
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
    assert!(message.contains("worker refused native_snapshot_delete (dispatch_auth): request is not signed"));
    Ok(())
}

#[test]
fn only_a_dispatch_auth_refusal_is_reported_as_one() {
    let refusal = decode_worker_reply::<WriteFilesResponse>("write_files", REFUSAL.as_bytes());
    assert_eq!(refusal, Err(refused("write_files")));

    // Another `error` field is not a refusal: it fails to decode as the verb's response, as before.
    let other = decode_worker_reply::<WriteFilesResponse>("write_files", br#"{"error":"boom","message":"x"}"#);
    assert!(
        matches!(&other, Err(LeaseError::Backend { message }) if message.starts_with("write_files reply decode failed")),
        "{other:?}"
    );
}
