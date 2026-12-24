use axum::Router;
use axum::extract::Path as AxPath;
use axum::http::StatusCode as AxStatus;
use axum::response::IntoResponse;
use axum::routing::get;

use super::*;

/// Shapes recorded from Cosmonic Desktop 0.5.33 with read-only GETs.
const LIST_FIXTURE: &str = r#"[{"workload":{"apiVersion":"runtime.wasmcloud.dev/v1alpha1","kind":"Workload","metadata":{"name":"example-api","namespace":"default","annotations":{"desktop.cosmonic.com/enabled":"true","desktop.cosmonic.com/unsafe-allow-unsigned":"true"}},"spec":{"hostInterfaces":[{"namespace":"wasi","package":"http","interfaces":["incoming-handler"],"config":{"host":"example-api.localhost"}}],"components":[{"name":"example-api","image":"oci.localhost:8200/apps/example-api:0.1.2@sha256:2007","poolSize":1,"maxInvocations":0,"maxConcurrency":0,"localResources":{}}]}},"status":{"state":"running","imageDigests":{"example-api":"sha256:2007"},"lastTransition":"2026-12-02T05:41:43.097Z","observedRevision":3,"specHash":"ce","desiredSpecHash":"ce","restarts":0,"invocationsTotal":0,"invocationsPerMin":0,"componentInterfaces":{"example-api":{"imports":["wasi:cli/stdout"],"exports":["wasi:http/incoming-handler"]}},"signature":"unsigned_allowed"}}]"#;
const NOT_FOUND_FIXTURE: &str = r#"{"code":"not_found","message":"no workload default/nonexistent"}"#;

#[test]
fn decodes_the_recorded_list_shape() {
    let entries: Vec<WorkloadEntry> = serde_json::from_str(LIST_FIXTURE).expect("decodes");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "example-api");
    assert_eq!(entries[0].namespace, "default");
    assert_eq!(entries[0].status.state, crate::WorkloadState::Running);
    assert_eq!(entries[0].status.signature.as_deref(), Some("unsigned_allowed"));
    assert_eq!(entries[0].status.observed_revision, Some(3));
}

#[test]
fn decodes_the_recorded_error_shape() {
    let err = rejected(StatusCode::NOT_FOUND, NOT_FOUND_FIXTURE.as_bytes());
    let HostControlError::Rejected { code, message, .. } = err else {
        panic!("wrong variant")
    };
    assert_eq!(code, "not_found");
    assert!(message.contains("nonexistent"));
}

#[test]
fn a_non_json_error_body_is_kept_as_the_message() {
    let HostControlError::Rejected { code, message, .. } = rejected(StatusCode::BAD_GATEWAY, b"oops") else {
        panic!("wrong variant")
    };
    assert_eq!((code.as_str(), message.as_str()), ("unknown", "oops"));
}

#[test]
fn segments_reject_path_tricks() {
    for bad in ["", "..", "a/b", "a?b", "a b", "a#"] {
        assert!(segment(bad).is_err(), "{bad:?}");
    }
    assert!(segment("lease-a1.b_c").is_ok());
}

async fn serve() -> (tempfile::TempDir, DesktopHostControl) {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("d.sock");
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
    let app = Router::new()
        .route(
            "/v1/workloads",
            get(|| async { LIST_FIXTURE.into_response() }).post(|| async { AxStatus::CONFLICT.into_response() }),
        )
        .route(
            "/v1/workloads/{ns}/{name}",
            get(|AxPath((_, name)): AxPath<(String, String)>| async move {
                if name == "example-api" {
                    (
                        AxStatus::OK,
                        LIST_FIXTURE.trim_start_matches('[').trim_end_matches(']').to_string(),
                    )
                        .into_response()
                } else {
                    (AxStatus::NOT_FOUND, NOT_FOUND_FIXTURE).into_response()
                }
            })
            .delete(|| async { AxStatus::NOT_FOUND.into_response() }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (dir, DesktopHostControl::new(socket))
}

#[tokio::test]
async fn get_distinguishes_a_found_workload_from_a_missing_one() {
    let (_dir, control) = serve().await;
    let found = control.get("default", "example-api").await.expect("ok").expect("found");
    assert_eq!(found.status.state, crate::WorkloadState::Running);
    assert_eq!(found.annotations.len(), 2);
    assert!(control.get("default", "nonexistent").await.expect("ok").is_none());
}

#[tokio::test]
async fn list_decodes_entries() {
    let (_dir, control) = serve().await;
    assert_eq!(control.list("default").await.expect("ok").len(), 1);
}

#[tokio::test]
async fn list_keeps_only_the_namespace_asked_for() {
    let (_dir, control) = serve().await;
    assert!(control.list("elsewhere").await.expect("ok").is_empty());
}

#[tokio::test]
async fn deleting_a_missing_workload_is_idempotent() {
    let (_dir, control) = serve().await;
    control.delete("default", "gone").await.expect("idempotent");
}

#[tokio::test]
async fn applying_an_existing_workload_surfaces_the_conflict() {
    let (_dir, control) = serve().await;
    let env = std::collections::BTreeMap::new();
    let input = crate::WorkloadRenderInput {
        namespace: "default",
        worker_id: "w",
        lease_id: "l",
        attempt: "1",
        image: "i",
        env: &env,
        run_token: "t",
        ingress_domain: "localhost",
        allow_unsigned: true,
        memory_mib: std::num::NonZeroU32::new(64).expect("non-zero"),
        allowed_hosts: &[],
    };
    let err = control.apply(&input).await.expect_err("conflict");
    assert!(matches!(
        err,
        HostControlError::Rejected {
            status: StatusCode::CONFLICT,
            ..
        }
    ));
}

#[tokio::test]
async fn an_unreachable_socket_is_a_request_error() {
    let control = DesktopHostControl::new("/nonexistent/desktop.sock");
    assert!(matches!(
        control.list("default").await,
        Err(HostControlError::Request(_))
    ));
}
