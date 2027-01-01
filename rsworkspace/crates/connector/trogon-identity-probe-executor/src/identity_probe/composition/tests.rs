use std::time::Duration;

use buffa::Message as _;
use futures::StreamExt as _;
use nkeys::XKey;
use trogon_connector_control::authorization_attempts::{
    AccountIdentity, IdentityError, IdentityProbeRequest, NatsSecretExchangeClient,
};
use trogon_nats::test_support::{CoreTestServer, confirm_subscribed};
use trogon_nats::{DottedNatsToken, NatsConfig, NatsTls, connect_with_inbox_prefix};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;

use super::NatsIdentityProbeExecutor;
use crate::identity_probe::{
    AuthorizedIdentityProbe, IdentityProbeAudit, IdentityProbeAuditAcceptance, IdentityProbeAuditRequest,
    IdentityProbeAuthority, IdentityProbeWorker, IdentityProbeWorkerKey, IdentityProviderTransport,
    LinearIdentityQuery, NatsIdentityProbeExchange, PinnedCustodyXkey, ProviderIdentityResponse,
};

const TENANT: &str = "tenant";
const WORKER_SERVICE: &str = "probe-worker";
const CONNECTIONS_SERVICE: &str = "connections";

struct Unused;

impl IdentityProbeAuthority for Unused {
    async fn authorize(&self, _request: &IdentityProbeRequest) -> Result<AuthorizedIdentityProbe, IdentityError> {
        Err(IdentityError::Missing("unused authority".to_owned()))
    }
}

impl IdentityProbeAudit for Unused {
    async fn accept(
        &self,
        _request: &IdentityProbeAuditRequest,
    ) -> Result<IdentityProbeAuditAcceptance, IdentityError> {
        Err(IdentityError::Missing("unused audit".to_owned()))
    }
}

impl IdentityProviderTransport for Unused {
    async fn post_graphql(
        &self,
        _query: &'static LinearIdentityQuery,
        _bearer: &[u8],
    ) -> Result<ProviderIdentityResponse, IdentityError> {
        Err(IdentityError::Missing("unused provider".to_owned()))
    }
}

#[tokio::test]
async fn composed_executor_reads_receipts_through_the_connections_service_route() {
    let server = CoreTestServer::start().await;
    let config = NatsConfig::from_url(server.address()).with_tls(NatsTls::Disabled);
    let worker_exchange = NatsIdentityProbeExchange::connect(&config, TENANT, WORKER_SERVICE, Duration::from_secs(2))
        .await
        .expect("worker exchange");
    let connections_inbox =
        DottedNatsToken::new(format!("_INBOX.{TENANT}.service.{CONNECTIONS_SERVICE}")).expect("inbox");
    let connections_client = connect_with_inbox_prefix(&config, Duration::from_secs(2), &connections_inbox)
        .await
        .expect("connections client");
    let connections =
        NatsSecretExchangeClient::new(connections_client, TENANT, CONNECTIONS_SERVICE).expect("connections exchange");
    let executor = NatsIdentityProbeExecutor::new(worker(), Unused, Unused, Unused, worker_exchange, connections);
    let attempt_ref = types::AuthorizationAttemptRef {
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt".to_owned(),
        }
        .into(),
        resource_parent: types::ProjectResourceParent::default().into(),
    };
    let staged_bundle_ref = SecretVersionRef {
        secret: SecretRef { id: "b".repeat(43) }.into(),
        version: 1,
    };
    let correlation_id = types::AuditCorrelationId {
        value: "post-exchange.test".to_owned(),
    };
    let expected_request = exchange_v1::GetAccountIdentityReceiptRequest {
        attempt_ref: exchange_v1::AttemptRef {
            attempt: attempt_ref.clone().into(),
            staged_bundle_ref: staged_bundle_ref.clone().into(),
        }
        .into(),
        correlation_id: correlation_id.clone().into(),
    };
    let receipt = exchange_v1::AccountIdentityReceipt {
        registry_epoch: 1,
        registry_revision: 2,
        ..Default::default()
    };
    let subscriber = async_nats::connect(server.address()).await.expect("subscriber");
    let mut subscription = subscriber
        .subscribe(format!(
            "{TENANT}.secrets.v1.service.{CONNECTIONS_SERVICE}.SecretExchangeService.GetAccountIdentityReceipt"
        ))
        .await
        .expect("subscribe");
    confirm_subscribed(&subscriber).await.expect("confirm subscription");
    let response = exchange_v1::GetAccountIdentityReceiptResponse {
        result: Some(exchange_v1::get_account_identity_receipt_response::Result::Receipt(
            Box::new(receipt.clone()),
        )),
    };
    let served = tokio::spawn(async move {
        let message = subscription.next().await.expect("request");
        let request =
            exchange_v1::GetAccountIdentityReceiptRequest::decode_from_slice(&message.payload).expect("decode request");
        let reply = message.reply.expect("reply subject").to_string();
        subscriber
            .publish(reply.clone(), response.encode_to_vec().into())
            .await
            .expect("publish response");
        subscriber.flush().await.expect("flush response");
        (request, reply)
    });

    let read = executor
        .receipt(&attempt_ref, &staged_bundle_ref, &correlation_id)
        .await
        .expect("receipt read")
        .expect("present");

    let (request, reply) = served.await.expect("served");
    assert_eq!(read, receipt);
    assert_eq!(request, expected_request);
    assert!(reply.starts_with("_INBOX.tenant.service.connections."), "{reply}");
}

fn worker() -> IdentityProbeWorker {
    let worker_key = XKey::new();
    let resolve_service = XKey::new();
    let identity_custody = XKey::new();
    IdentityProbeWorker::new(
        "probe-worker".to_owned(),
        IdentityProbeWorkerKey::from_seed(&worker_key.seed().expect("worker seed")).expect("worker key"),
        PinnedCustodyXkey::from_public_key(&resolve_service.public_key()).expect("resolve pin"),
        PinnedCustodyXkey::from_public_key(&identity_custody.public_key()).expect("identity pin"),
    )
}
