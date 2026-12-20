#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use futures::StreamExt as _;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_proto::connections::types::v1alpha1 as types;
use trogonai_proto::projects::projects::v1alpha1::ProjectId;
use trogonai_proto::secrets::credentials::v1alpha1 as credentials_v1;
use trogonai_proto::secrets::exchange::v1alpha1 as exchange_v1;
use trogonai_proto::secrets::v1alpha1::{SecretRef, SecretVersionRef};

use super::*;

const TENANT: &str = "tenant";
const RUNTIME_SERVICE: &str = "connections";
const STAGE_SUBJECT: &str = "tenant.secrets.v1.service.connections.SecretExchangeService.GetStagedTokenBundle";
const PROTECT_SUBJECT: &str = "tenant.secrets.v1.service.connections.SecretExchangeService.ProtectStagePromotion";
const PROMOTE_SUBJECT: &str = "tenant.secrets.v1.service.connections.SecretExchangeService.PromoteTokenBundle";
const CLOSE_SUBJECT: &str = "tenant.secrets.v1.service.connections.SecretExchangeService.CloseStage";
const IDENTITY_SUBJECT: &str = "tenant.secrets.v1.service.connections.SecretExchangeService.GetAccountIdentityReceipt";

fn parent() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: "project".to_owned(),
        }
        .into(),
    }
}

fn attempt_ref() -> types::AuthorizationAttemptRef {
    types::AuthorizationAttemptRef {
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt".to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    }
}

fn staged_ref() -> SecretVersionRef {
    SecretVersionRef {
        secret: SecretRef { id: "b".repeat(43) }.into(),
        version: 1,
    }
}

fn live_ref() -> SecretRef {
    SecretRef { id: "c".repeat(43) }
}

fn protection() -> types::StagePromotionProtection {
    types::StagePromotionProtection {
        binding: types::StagePromotionBinding {
            attempt_ref: attempt_ref().into(),
            staged_bundle_ref: staged_ref().into(),
            connection_id: types::ConnectionId {
                value: "connection".to_owned(),
            }
            .into(),
            authorization_generation: 1,
        }
        .into(),
        stage_stream_revision: 3,
    }
}

fn stage_attempt_ref() -> exchange_v1::AttemptRef {
    exchange_v1::AttemptRef {
        attempt: attempt_ref().into(),
        staged_bundle_ref: staged_ref().into(),
    }
}

fn staged_bundle() -> exchange_v1::StagedTokenBundle {
    exchange_v1::StagedTokenBundle {
        recorded_at: Default::default(),
        stage: stage_attempt_ref().into(),
        bundle: credentials_v1::TokenBundle {
            secret_version_ref: staged_ref().into(),
            ..Default::default()
        }
        .into(),
        live_secret_ref: live_ref().into(),
        live_bundle_generation: 7,
    }
}

async fn serve_once<Req, Resp>(
    client: async_nats::Client,
    subject: &'static str,
    response: Resp,
) -> tokio::task::JoinHandle<Req>
where
    Req: buffa::Message + Send + 'static,
    Resp: buffa::Message + Send + 'static,
{
    let mut subscription = client.subscribe(subject).await.expect("subscribe");
    tokio::spawn(async move {
        let message = subscription.next().await.expect("request");
        let request = Req::decode_from_slice(&message.payload).expect("decode request");
        let reply = message.reply.expect("reply subject");
        client
            .publish(reply, response.encode_to_vec().into())
            .await
            .expect("publish response");
        request
    })
}

#[test]
fn staged_metadata_keeps_custody_time_and_accepts_older_replies() {
    let old = staged_bundle();
    assert_eq!(
        validate_staged(old.clone(), &attempt_ref(), Some(&staged_ref()))
            .unwrap()
            .recorded_at,
        None
    );

    let recorded_at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(123);
    let mut current = old;
    current.recorded_at = buffa_types::google::protobuf::Timestamp::from(recorded_at).into();
    assert_eq!(
        validate_staged(current, &attempt_ref(), Some(&staged_ref()))
            .unwrap()
            .recorded_at,
        Some(recorded_at)
    );
}

#[tokio::test]
async fn reads_authoritative_stage_metadata_on_the_protected_route() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let expected = exchange_v1::GetStagedTokenBundleRequest {
        attempt_ref: attempt_ref().into(),
        staged_bundle_ref: staged_ref().into(),
    };
    let served = serve_once::<exchange_v1::GetStagedTokenBundleRequest, _>(
        client.clone(),
        STAGE_SUBJECT,
        exchange_v1::GetStagedTokenBundleResponse {
            result: Some(exchange_v1::get_staged_token_bundle_response::Result::from(
                staged_bundle(),
            )),
        },
    )
    .await;
    let custody = NatsSecretExchangeClient::new(client, TENANT, RUNTIME_SERVICE).expect("custody");

    let facts = custody
        .staged(&attempt_ref(), Some(&staged_ref()))
        .await
        .expect("staged")
        .expect("present");

    assert_eq!(facts.staged_bundle_ref, staged_ref());
    assert_eq!(facts.live_secret_ref, live_ref());
    assert_eq!(facts.live_bundle_generation, 7);
    assert_eq!(served.await.expect("served"), expected);
}

#[tokio::test]
async fn admitted_stage_absence_is_not_an_error() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let served = serve_once::<exchange_v1::GetStagedTokenBundleRequest, _>(
        client.clone(),
        STAGE_SUBJECT,
        exchange_v1::GetStagedTokenBundleResponse {
            result: Some(exchange_v1::get_staged_token_bundle_response::Result::from(
                buffa_types::google::protobuf::Empty::default(),
            )),
        },
    )
    .await;
    let custody = NatsSecretExchangeClient::new(client, TENANT, RUNTIME_SERVICE).expect("custody");

    assert!(custody.staged(&attempt_ref(), None).await.expect("absence").is_none());
    served.await.expect("served");
}

#[tokio::test]
async fn protection_must_match_the_requested_binding() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let mut wrong = protection();
    wrong.stage_stream_revision = 0;
    let served = serve_once::<exchange_v1::ProtectStagePromotionRequest, _>(
        client.clone(),
        PROTECT_SUBJECT,
        exchange_v1::ProtectStagePromotionResponse {
            result: Some(exchange_v1::protect_stage_promotion_response::Result::from(wrong)),
        },
    )
    .await;
    let custody = NatsSecretExchangeClient::new(client, TENANT, RUNTIME_SERVICE).expect("custody");
    let binding = protection().binding.as_option().cloned().expect("binding");

    let error = custody.protect(binding).await.expect_err("invalid protection");

    assert!(matches!(error, StageError::Invalid(_)), "{error:?}");
    served.await.expect("served");
}

#[tokio::test]
async fn promotion_uses_only_protection_and_needs_no_close_round_trip() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let protection = protection();
    let promotion = exchange_v1::TokenBundlePromotion {
        protection: protection.clone().into(),
        live_bundle_ref: SecretVersionRef {
            secret: live_ref().into(),
            version: 1,
        }
        .into(),
        live_bundle_generation: 7,
        live_stream_revision: 11,
    };
    let promote_served = serve_once::<exchange_v1::PromoteTokenBundleRequest, _>(
        client.clone(),
        PROMOTE_SUBJECT,
        exchange_v1::PromoteTokenBundleResponse {
            result: Some(exchange_v1::promote_token_bundle_response::Result::from(promotion)),
        },
    )
    .await;
    let custody =
        NatsStageCustody::new(NatsSecretExchangeClient::new(client, TENANT, RUNTIME_SERVICE).expect("custody"));

    custody.promote(protection.clone()).await.expect("promote");

    let promote_request = promote_served.await.expect("promote request");
    assert_eq!(
        promote_request.protection.as_option(),
        Some(&protection),
        "promotion must be derived from protection only"
    );
}

#[tokio::test]
async fn discard_closes_with_terminal_attempt_evidence() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let closure = exchange_v1::StageClosure {
        stage: stage_attempt_ref().into(),
        stage_stream_revision: 4,
    };
    let served = serve_once::<exchange_v1::CloseStageRequest, _>(
        client.clone(),
        CLOSE_SUBJECT,
        exchange_v1::CloseStageResponse {
            result: Some(exchange_v1::close_stage_response::Result::from(closure)),
        },
    )
    .await;
    let custody =
        NatsStageCustody::new(NatsSecretExchangeClient::new(client, TENANT, RUNTIME_SERVICE).expect("custody"));

    custody
        .discard(
            &attempt_ref(),
            &staged_ref(),
            9,
            types::StageDiscardTerminalOutcome::Cancelled,
        )
        .await
        .expect("discard");

    let request = served.await.expect("close request");
    assert_eq!(request.stage.as_option(), Some(&stage_attempt_ref()));
    let Some(exchange_v1::close_stage_request::Evidence::Discard(discard)) = request.evidence else {
        panic!("expected terminal discard evidence");
    };
    assert_eq!(discard.attempt_ref.as_option(), Some(&attempt_ref()));
    assert_eq!(discard.terminal_attempt_revision, 9);
    assert_eq!(
        discard.terminal_outcome.as_known(),
        Some(types::StageDiscardTerminalOutcome::Cancelled)
    );
}

#[tokio::test]
async fn reads_the_identity_receipt_by_exact_attempt_stage_and_correlation() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let correlation = types::AuditCorrelationId {
        value: "post-exchange.test".to_owned(),
    };
    let expected = exchange_v1::GetAccountIdentityReceiptRequest {
        attempt_ref: stage_attempt_ref().into(),
        correlation_id: correlation.clone().into(),
    };
    let receipt = exchange_v1::AccountIdentityReceipt {
        attempt_ref: stage_attempt_ref().into(),
        registry_epoch: 1,
        registry_revision: 2,
        ..Default::default()
    };
    let served = serve_once::<exchange_v1::GetAccountIdentityReceiptRequest, _>(
        client.clone(),
        IDENTITY_SUBJECT,
        exchange_v1::GetAccountIdentityReceiptResponse {
            result: Some(exchange_v1::get_account_identity_receipt_response::Result::from(
                receipt.clone(),
            )),
        },
    )
    .await;
    let identity = NatsAccountIdentityReceipts::new(
        NatsSecretExchangeClient::new(client, TENANT, RUNTIME_SERVICE).expect("custody"),
    );

    let read = identity
        .receipt(&attempt_ref(), &staged_ref(), &correlation)
        .await
        .expect("receipt")
        .expect("present");

    assert_eq!(read, receipt);
    assert_eq!(served.await.expect("served"), expected);
}

#[tokio::test]
async fn receipt_client_does_not_fake_the_identity_probe() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let identity = NatsAccountIdentityReceipts::new(
        NatsSecretExchangeClient::new(client, TENANT, RUNTIME_SERVICE).expect("custody"),
    );
    let request = IdentityProbeRequest {
        attempt_ref: attempt_ref(),
        staged_bundle_ref: staged_ref(),
        connector_release: Default::default(),
        identity_probe: Default::default(),
        correlation_id: types::AuditCorrelationId {
            value: "post-exchange.test".to_owned(),
        },
        observed_at: Default::default(),
    };

    let error = identity
        .probe(request)
        .await
        .expect_err("probe must stay executor-owned");

    assert!(matches!(error, IdentityError::Missing(_)), "{error:?}");
}

#[tokio::test]
async fn rejects_route_tokens_that_could_escape_the_custody_namespace() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;

    assert!(NatsSecretExchangeClient::new(client.clone(), "tenant.>", RUNTIME_SERVICE).is_err());
    assert!(NatsSecretExchangeClient::new(client.clone(), TENANT, "connections.other").is_err());
    assert!(NatsSecretExchangeClient::new(client, "", RUNTIME_SERVICE).is_err());
}
