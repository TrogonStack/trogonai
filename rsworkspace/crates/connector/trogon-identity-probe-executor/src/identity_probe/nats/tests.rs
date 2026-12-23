use std::time::Duration;

use futures::StreamExt as _;
use trogon_nats::test_support::{CoreTestServer, confirm_subscribed};
use trogon_nats::{NatsConfig, NatsTls};
use trogonai_proto::secrets::exchange::v1alpha1 as exchange_v1;

use super::*;

const TENANT: &str = "tenant";
const WORKER_SERVICE: &str = "probe-worker";

#[test]
fn route_uses_the_protected_service_and_worker_scoped_reply_namespace() {
    let route = NatsIdentityProbeRoute::new(TENANT, WORKER_SERVICE).expect("route");

    assert_eq!(route.inbox_prefix().as_str(), "_INBOX.tenant.service.probe-worker");
    for method in ["ResolveForTrustedUse", "FingerprintAccountIdentity"] {
        assert_eq!(
            route.endpoint(method).expect("endpoint").subject().as_str(),
            format!("tenant.secrets.v1.service.probe-worker.SecretExchangeService.{method}")
        );
    }
    assert!(NatsIdentityProbeRoute::new("tenant.>", WORKER_SERVICE).is_err());
    assert!(NatsIdentityProbeRoute::new(TENANT, "connections.other").is_err());
}

#[tokio::test]
async fn staged_resolve_uses_the_worker_route_and_scoped_reply() {
    let server = CoreTestServer::start().await;
    let subscriber = async_nats::connect(server.address()).await.expect("subscriber");
    let served = serve_once::<exchange_v1::ResolveForTrustedUseRequest, _>(
        subscriber,
        format!("{TENANT}.secrets.v1.service.{WORKER_SERVICE}.SecretExchangeService.ResolveForTrustedUse"),
        exchange_v1::ResolveForTrustedUseResponse {
            result: Some(exchange_v1::resolve_for_trusted_use_response::Result::Access(
                Box::default(),
            )),
        },
    )
    .await;
    let exchange = connected_exchange(&server).await;

    exchange
        .resolve(exchange_v1::ResolveForTrustedUseRequest::default())
        .await
        .expect("resolve");

    let (request, reply) = served.await.expect("served");
    assert_eq!(request, exchange_v1::ResolveForTrustedUseRequest::default());
    assert!(reply.starts_with("_INBOX.tenant.service.probe-worker."), "{reply}");
}

#[tokio::test]
async fn fingerprint_uses_the_worker_route_and_scoped_reply() {
    let server = CoreTestServer::start().await;
    let subscriber = async_nats::connect(server.address()).await.expect("subscriber");
    let receipt = exchange_v1::AccountIdentityReceipt {
        registry_epoch: 1,
        registry_revision: 2,
        ..Default::default()
    };
    let served = serve_once::<exchange_v1::FingerprintAccountIdentityRequest, _>(
        subscriber,
        format!("{TENANT}.secrets.v1.service.{WORKER_SERVICE}.SecretExchangeService.FingerprintAccountIdentity"),
        exchange_v1::FingerprintAccountIdentityResponse {
            result: Some(exchange_v1::fingerprint_account_identity_response::Result::Identified(
                Box::new(receipt.clone()),
            )),
        },
    )
    .await;
    let exchange = connected_exchange(&server).await;
    let request = exchange_v1::FingerprintAccountIdentityRequest {
        xkey_sealed_probe: vec![7; 32],
        ..Default::default()
    };

    let returned = exchange.fingerprint(request.clone()).await.expect("fingerprint");

    let (served_request, reply) = served.await.expect("served");
    assert_eq!(returned, receipt);
    assert_eq!(served_request, request);
    assert!(reply.starts_with("_INBOX.tenant.service.probe-worker."), "{reply}");
}

async fn connected_exchange(server: &CoreTestServer) -> NatsIdentityProbeExchange {
    let config = NatsConfig::from_url(server.address()).with_tls(NatsTls::Disabled);
    NatsIdentityProbeExchange::connect(&config, TENANT, WORKER_SERVICE, Duration::from_secs(2))
        .await
        .expect("worker exchange")
}

async fn serve_once<Req, Resp>(
    client: async_nats::Client,
    subject: String,
    response: Resp,
) -> tokio::task::JoinHandle<(Req, String)>
where
    Req: buffa::Message + Send + 'static,
    Resp: buffa::Message + Send + 'static,
{
    let mut subscription = client.subscribe(subject).await.expect("subscribe");
    confirm_subscribed(&client).await.expect("confirm subscription");
    tokio::spawn(async move {
        let message = subscription.next().await.expect("request");
        let request = Req::decode_from_slice(&message.payload).expect("decode request");
        let reply = message.reply.expect("reply subject");
        client
            .publish(reply.clone(), response.encode_to_vec().into())
            .await
            .expect("publish response");
        client.flush().await.expect("flush response");
        (request, reply.to_string())
    })
}
