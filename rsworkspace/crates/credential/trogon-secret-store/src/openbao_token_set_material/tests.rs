use reqwest::StatusCode;
use serde_json::{Value, json};
use trogon_credential_domain::{AuditCorrelationId, CredentialOwnerId, CredentialStatus, CredentialVersion};

use super::*;
use crate::openbao_harness::{AuditedOpenBao, ScriptedOpenBao, StepClock, approle, grant, refusal};
use crate::{OpenBaoPolicyName, OpenBaoTokenRole, SecretStoreCreateTokenSet, TokenSetId, TokenSetLocator};

const LOGIN_TOKEN: &str = "fake-login-token";
const READ_CHILD_TOKEN: &str = "fake-token-set-read-child";
const WRITE_CHILD_TOKEN: &str = "fake-token-set-write-child";
const MATERIAL: &str = "fake-token-set-material";

fn correlation_id() -> AuditCorrelationId {
    AuditCorrelationId::new("token-set-operation-1").unwrap()
}

fn read_scope() -> OpenBaoChildTokens {
    OpenBaoChildTokens::new(
        OpenBaoTokenRole::new("token-set-read-role").unwrap(),
        OpenBaoPolicyName::new("token-set-read").unwrap(),
    )
}

fn write_scope() -> OpenBaoChildTokens {
    OpenBaoChildTokens::new(
        OpenBaoTokenRole::new("token-set-write-role").unwrap(),
        OpenBaoPolicyName::new("token-set-write").unwrap(),
    )
}

fn live_ref(version: u64) -> TokenSetRef {
    TokenSetRef::new(
        TokenSetLocator::live(
            CredentialOwnerId::new("tenant-1").unwrap(),
            TokenSetId::new("live-ref-1").unwrap(),
        ),
        CredentialVersion::new(version).unwrap(),
    )
}

fn staged_ref() -> TokenSetRef {
    TokenSetRef::new(
        TokenSetLocator::staged(
            CredentialOwnerId::new("tenant-1").unwrap(),
            TokenSetId::new("attempt-1").unwrap(),
        ),
        CredentialVersion::initial(),
    )
}

#[tokio::test]
async fn docker_openbao_stages_and_rotates_token_sets_as_the_runtime_approle() {
    let bao = AuditedOpenBao::start().await;
    let (approle, scopes) = bao.provision_token_set_approle().await;
    let reference = live_ref(1);
    let correlation = correlation_id();
    let seeded = bao
        .root_store()
        .create_token_set(
            reference.locator(),
            SecretString::new(MATERIAL).unwrap(),
            TokenSetCreatePolicy::Live,
            &correlation,
        )
        .await
        .expect("seed one CAS-required token set");
    assert_eq!(seeded, reference);

    let material = OpenBaoTokenSetMaterial::login(
        bao.address(),
        OpenBaoTransport::PlaintextAllowed,
        OpenBaoMount::default(),
        approle.clone(),
        scopes.clone(),
    )
    .await
    .expect("runtime AppRole login");
    let creator = material.creator(scopes.clone());
    let staged = staged_ref();
    let staged_written = creator
        .create_token_set(
            staged.locator(),
            SecretString::new(MATERIAL).unwrap(),
            TokenSetCreatePolicy::Staged,
            &correlation,
        )
        .await
        .expect("runtime stage creation");
    assert_eq!(staged_written, staged);
    assert!(matches!(
        creator
            .create_token_set(
                staged.locator(),
                SecretString::new("different-fixture-envelope").unwrap(),
                TokenSetCreatePolicy::Staged,
                &correlation,
            )
            .await,
        Err(TokenSetCreateError::AlreadyExists)
    ));
    let staged_read = material
        .get_token_set(&staged, &correlation)
        .await
        .expect("exact stage read");
    assert!(matches!(staged_read, SecretMaterial::Plaintext(value) if value.as_str() == MATERIAL));
    let destroyer = material.stage_destroyer(scopes.clone());
    let reason = SecretDestroyReason::new("fixture stage discarded").unwrap();
    destroyer
        .destroy_staged_token_set(&staged, &reason, &correlation)
        .await
        .expect("destroy the staged envelope");
    destroyer
        .destroy_staged_token_set(&staged, &reason, &correlation)
        .await
        .expect("retry staged destruction");
    assert!(matches!(
        material.get_token_set(&staged, &correlation).await,
        Err(TokenSetStoreError::Unreadable {
            status: CredentialStatus::Destroyed,
            ..
        })
    ));
    let first = material
        .get_token_set(&reference, &correlation)
        .await
        .expect("runtime read");
    assert!(matches!(first, SecretMaterial::Plaintext(value) if value.as_str() == MATERIAL));

    let rotated = material
        .compare_and_set_token_set(
            &reference,
            SecretString::new("rotated-fixture-material").unwrap(),
            &correlation,
        )
        .await
        .expect("runtime CAS");
    assert_eq!(rotated, live_ref(2));
    assert!(matches!(
        material
            .compare_and_set_token_set(&reference, SecretString::new(MATERIAL).unwrap(), &correlation)
            .await,
        Err(SecretStoreCasError::VersionConflict)
    ));
    let current = material
        .get_token_set(&rotated, &correlation)
        .await
        .expect("read successor");
    assert!(matches!(current, SecretMaterial::Plaintext(value) if value.as_str() == "rotated-fixture-material"));

    let wrong_scope = OpenBaoTokenSetMaterial::login_with_scopes(
        bao.address(),
        OpenBaoTransport::PlaintextAllowed,
        OpenBaoMount::default(),
        approle,
        crate::openbao_harness::child_tokens(),
        scopes,
    )
    .await
    .expect("runtime login with an unauthorized read child role");
    assert!(matches!(
        wrong_scope.get_token_set(&rotated, &correlation).await,
        Err(TokenSetStoreError::BackendUnavailable { .. })
    ));
}

fn active_version() -> Value {
    json!({ "deletion_time": "", "destroyed": false })
}

fn metadata(current_version: u64, versions: Value) -> (StatusCode, Value) {
    (
        StatusCode::OK,
        json!({
            "data": {
                "current_version": current_version,
                "cas_required": true,
                "max_versions": 2,
                "versions": versions,
            }
        }),
    )
}

fn material_response() -> (StatusCode, Value) {
    (StatusCode::OK, json!({ "data": { "data": { "value": MATERIAL } } }))
}

fn write_acknowledged(version: u64) -> (StatusCode, Value) {
    (StatusCode::OK, json!({ "data": { "version": version } }))
}

async fn scripted_material() -> (ScriptedOpenBao, OpenBaoTokenSetMaterial) {
    let openbao = ScriptedOpenBao::start([grant(LOGIN_TOKEN, 60, true)]).await;
    let material = OpenBaoTokenSetMaterial::login_with_clock(
        openbao.address(),
        OpenBaoTransport::PlaintextAllowed,
        OpenBaoMount::default(),
        approle("fake-role-id", "fake-secret-id"),
        read_scope(),
        write_scope(),
        StepClock::new().shared(),
    )
    .await
    .unwrap();
    (openbao, material)
}

#[tokio::test]
async fn get_mints_the_read_scope_and_reads_the_exact_token_set_version() {
    let (openbao, material) = scripted_material().await;
    openbao
        .answer_next([
            grant(READ_CHILD_TOKEN, 5, false),
            metadata(1, json!({ "1": active_version() })),
            material_response(),
        ])
        .await;

    let read = material.get_token_set(&live_ref(1), &correlation_id()).await.unwrap();

    assert_eq!(read.as_plaintext().unwrap().as_str(), MATERIAL);
    let calls = openbao.calls().await;
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].path, "/v1/auth/approle/login");
    assert_eq!(calls[1].path, "/v1/auth/token/create/token-set-read-role");
    assert_eq!(calls[1].token.as_deref(), Some(LOGIN_TOKEN));
    assert_eq!(calls[1].correlation_id.as_deref(), Some("token-set-operation-1"));
    assert_eq!(
        calls[1].body,
        json!({
            "policies": ["token-set-read"],
            "no_default_policy": true,
            "ttl": "5s",
            "num_uses": 2,
            "renewable": false,
            "display_name": "token-set-material-read",
            "meta": { "correlation_id": "token-set-operation-1" },
        })
    );
    assert_eq!(calls[2].method, "GET");
    assert_eq!(
        calls[2].path,
        "/v1/secret/metadata/trogonai/tenant-1/token-sets/live-ref-1"
    );
    assert_eq!(calls[2].token.as_deref(), Some(READ_CHILD_TOKEN));
    assert_eq!(calls[3].method, "GET");
    assert_eq!(calls[3].path, "/v1/secret/data/trogonai/tenant-1/token-sets/live-ref-1");
    assert_eq!(calls[3].query.as_deref(), Some("version=1"));
    assert_eq!(calls[3].token.as_deref(), Some(READ_CHILD_TOKEN));
    assert!(
        calls[2..]
            .iter()
            .all(|call| call.correlation_id.as_deref() == Some("token-set-operation-1"))
    );
}

#[tokio::test]
async fn create_mints_only_the_explicit_scope_and_keeps_cas_zero() {
    let (openbao, material) = scripted_material().await;
    let creator = material.creator(OpenBaoChildTokens::new(
        OpenBaoTokenRole::new("token-set-create-role").unwrap(),
        OpenBaoPolicyName::new("token-set-create").unwrap(),
    ));
    let reference = staged_ref();
    let correlation = correlation_id();
    assert!(matches!(
        creator
            .create_token_set(
                reference.locator(),
                SecretString::new(MATERIAL).unwrap(),
                TokenSetCreatePolicy::Live,
                &correlation
            )
            .await,
        Err(TokenSetCreateError::StoragePolicy {
            policy: TokenSetCreatePolicy::Staged
        })
    ));
    assert_eq!(openbao.calls().await.len(), 1);
    openbao
        .answer_next([
            grant(WRITE_CHILD_TOKEN, 5, false),
            (
                StatusCode::OK,
                json!({"data": {"current_version": 0, "max_versions": 1, "versions": {}}}),
            ),
            write_acknowledged(1),
        ])
        .await;
    let written = creator
        .create_token_set(
            reference.locator(),
            SecretString::new(MATERIAL).unwrap(),
            TokenSetCreatePolicy::Staged,
            &correlation,
        )
        .await
        .unwrap();
    assert_eq!(written, reference);
    let calls = openbao.calls().await;
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[1].path, "/v1/auth/token/create/token-set-create-role");
    assert_eq!(calls[1].body["policies"], json!(["token-set-create"]));
    assert_eq!(calls[1].body["num_uses"], 5);
    assert_eq!(calls[3].body["options"], json!({ "cas": 0 }));
    assert!(
        calls[2..]
            .iter()
            .all(|call| call.token.as_deref() == Some(WRITE_CHILD_TOKEN))
    );
}

#[tokio::test]
async fn stage_destroy_mints_the_cleanup_scope_and_rejects_live_material() {
    let (openbao, material) = scripted_material().await;
    let destroyer = material.stage_destroyer(OpenBaoChildTokens::new(
        OpenBaoTokenRole::new("token-set-destroy-role").unwrap(),
        OpenBaoPolicyName::new("token-set-stage-destroy").unwrap(),
    ));
    let reference = staged_ref();
    let later_stage = TokenSetRef::new(reference.locator().clone(), CredentialVersion::new(2).unwrap());
    let reason = SecretDestroyReason::new("fixture stage discarded").unwrap();
    let correlation = correlation_id();
    for rejected in [live_ref(1), later_stage] {
        assert!(matches!(
            destroyer
                .destroy_staged_token_set(&rejected, &reason, &correlation)
                .await,
            Err(TokenSetStoreError::BackendUnavailable { .. })
        ));
    }
    assert_eq!(openbao.calls().await.len(), 1);
    openbao
        .answer_next([
            grant(WRITE_CHILD_TOKEN, 5, false),
            metadata(1, json!({"1": active_version()})),
            (StatusCode::NO_CONTENT, Value::Null),
        ])
        .await;
    destroyer
        .destroy_staged_token_set(&reference, &reason, &correlation)
        .await
        .unwrap();
    let calls = openbao.calls().await;
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[1].path, "/v1/auth/token/create/token-set-destroy-role");
    assert_eq!(calls[1].body["policies"], json!(["token-set-stage-destroy"]));
    assert_eq!(calls[1].body["num_uses"], 2);
    assert_eq!(
        calls[3].path,
        "/v1/secret/destroy/trogonai/tenant-1/token-sets/staged/attempt-1"
    );
    assert_eq!(calls[3].body, json!({ "versions": [1] }));
    assert!(
        calls[2..]
            .iter()
            .all(|call| call.token.as_deref() == Some(WRITE_CHILD_TOKEN)
                && call.correlation_id.as_deref() == Some(correlation.as_str()))
    );
}

#[tokio::test]
async fn cas_mints_the_write_scope_and_uses_the_exact_conditional_write() {
    let (openbao, material) = scripted_material().await;
    openbao
        .answer_next([
            grant(WRITE_CHILD_TOKEN, 5, false),
            metadata(1, json!({ "1": active_version() })),
            write_acknowledged(2),
        ])
        .await;

    let written = material
        .compare_and_set_token_set(
            &live_ref(1),
            SecretString::new("next-envelope").unwrap(),
            &correlation_id(),
        )
        .await
        .unwrap();

    assert_eq!(written, live_ref(2));
    let calls = openbao.calls().await;
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[1].path, "/v1/auth/token/create/token-set-write-role");
    assert_eq!(
        calls[1].body,
        json!({
            "policies": ["token-set-write"],
            "no_default_policy": true,
            "ttl": "5s",
            "num_uses": 3,
            "renewable": false,
            "display_name": "token-set-material-write",
            "meta": { "correlation_id": "token-set-operation-1" },
        })
    );
    assert_eq!(calls[2].method, "GET");
    assert_eq!(
        calls[2].path,
        "/v1/secret/metadata/trogonai/tenant-1/token-sets/live-ref-1"
    );
    assert_eq!(calls[3].method, "POST");
    assert_eq!(calls[3].path, "/v1/secret/data/trogonai/tenant-1/token-sets/live-ref-1");
    assert_eq!(
        calls[3].body,
        json!({ "options": { "cas": 1 }, "data": { "value": "next-envelope" } })
    );
    assert!(
        calls[2..]
            .iter()
            .all(|call| call.token.as_deref() == Some(WRITE_CHILD_TOKEN))
    );
}

#[tokio::test]
async fn cas_conflict_reconciles_with_the_same_write_child() {
    let (openbao, material) = scripted_material().await;
    openbao
        .answer_next([
            grant(WRITE_CHILD_TOKEN, 5, false),
            metadata(1, json!({ "1": active_version() })),
            refusal(
                StatusCode::BAD_REQUEST,
                "check-and-set parameter did not match the current version",
            ),
            metadata(2, json!({ "1": active_version(), "2": active_version() })),
        ])
        .await;

    let error = material
        .compare_and_set_token_set(
            &live_ref(1),
            SecretString::new("next-envelope").unwrap(),
            &correlation_id(),
        )
        .await
        .unwrap_err();

    assert_eq!(error, SecretStoreCasError::VersionConflict);
    let calls = openbao.calls().await;
    assert_eq!(calls.len(), 5);
    assert_eq!(calls[4].method, "GET");
    assert_eq!(
        calls[4].path,
        "/v1/secret/metadata/trogonai/tenant-1/token-sets/live-ref-1"
    );
    assert_eq!(calls[4].token.as_deref(), Some(WRITE_CHILD_TOKEN));
}

#[tokio::test]
async fn staged_cas_is_refused_before_minting_a_write_child() {
    let (openbao, material) = scripted_material().await;

    let error = material
        .compare_and_set_token_set(
            &staged_ref(),
            SecretString::new("next-envelope").unwrap(),
            &correlation_id(),
        )
        .await
        .unwrap_err();

    assert_eq!(error, SecretStoreCasError::StoragePolicy);
    assert_eq!(openbao.calls().await.len(), 1, "only the AppRole login");
}

#[tokio::test]
async fn read_child_refusal_never_falls_back_to_the_login_token() {
    let (openbao, material) = scripted_material().await;
    openbao
        .answer_next([refusal(StatusCode::FORBIDDEN, "permission denied")])
        .await;

    let error = material
        .get_token_set(&live_ref(1), &correlation_id())
        .await
        .unwrap_err();

    assert!(matches!(error, TokenSetStoreError::BackendUnavailable { .. }));
    assert_eq!(openbao.calls().await.len(), 2, "login and refused child mint only");
}

#[tokio::test]
async fn cas_child_refusal_never_falls_back_to_the_login_token() {
    let (openbao, material) = scripted_material().await;
    openbao
        .answer_next([refusal(StatusCode::FORBIDDEN, "permission denied")])
        .await;

    let error = material
        .compare_and_set_token_set(
            &live_ref(1),
            SecretString::new("next-envelope").unwrap(),
            &correlation_id(),
        )
        .await
        .unwrap_err();

    assert_eq!(error, SecretStoreCasError::Unavailable);
    assert_eq!(openbao.calls().await.len(), 2, "login and refused child mint only");
}

#[tokio::test]
async fn single_scope_login_uses_that_scope_for_material_reads() {
    let openbao = ScriptedOpenBao::start([grant(LOGIN_TOKEN, 60, true)]).await;
    let scope = OpenBaoChildTokens::new(
        OpenBaoTokenRole::new("combined-token-set-role").unwrap(),
        OpenBaoPolicyName::new("token-set-runtime").unwrap(),
    );
    let material = OpenBaoTokenSetMaterial::login(
        openbao.address(),
        OpenBaoTransport::PlaintextAllowed,
        OpenBaoMount::default(),
        approle("fake-role-id", "fake-secret-id"),
        scope,
    )
    .await
    .unwrap();
    openbao
        .answer_next([
            grant(READ_CHILD_TOKEN, 5, false),
            metadata(1, json!({ "1": active_version() })),
            material_response(),
        ])
        .await;

    material.get_token_set(&live_ref(1), &correlation_id()).await.unwrap();

    let calls = openbao.calls().await;
    assert_eq!(calls[1].path, "/v1/auth/token/create/combined-token-set-role");
    assert_eq!(calls[1].body["policies"], json!(["token-set-runtime"]));
}

#[tokio::test]
async fn debug_never_contains_tokens_or_returned_material() {
    let (openbao, material) = scripted_material().await;
    openbao
        .answer_next([
            grant(READ_CHILD_TOKEN, 5, false),
            metadata(1, json!({ "1": active_version() })),
            material_response(),
        ])
        .await;

    material.get_token_set(&live_ref(1), &correlation_id()).await.unwrap();
    let debug = format!("{material:?}");

    assert!(!debug.contains(LOGIN_TOKEN));
    assert!(!debug.contains(READ_CHILD_TOKEN));
    assert!(!debug.contains("fake-secret-id"));
    assert!(!debug.contains(MATERIAL));
}
