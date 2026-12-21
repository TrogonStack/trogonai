use std::sync::Arc;

use trogon_workload_identity::ConfidentialHop;

use crate::constants::{GRANT_SUBJECT, ISSUE_SUBJECT, REVOKE_SUBJECT, ROTATE_SUBJECT};
use crate::{BrokerService, ServiceError, ServiceSubscriptions, TlsRequiredClient};

impl BrokerService {
    /// Subscribes `client` to the request subjects. Nothing is known about how `client` reaches its servers, so a
    /// broker that signs grants refuses to run on it ([`ServiceError::GrantsNeedTls`]): use
    /// [`subscribe_requiring_tls`](Self::subscribe_requiring_tls) for that broker. A broker without grants may run
    /// over plaintext, for development.
    pub async fn subscribe(self: Arc<Self>, client: async_nats::Client) -> Result<ServiceSubscriptions, ServiceError> {
        if self.broker.signs_grants() {
            return Err(ServiceError::GrantsNeedTls);
        }
        self.subscribe_over(client, None).await
    }

    /// Connects with `options` and TLS required, then subscribes to the request subjects. async-nats then refuses
    /// every server that does not offer TLS, on the first connect, every reconnect and every discovered server, so
    /// each grant request this broker receives came over TLS. `options` that set `tls_optional()` fail to connect.
    pub async fn subscribe_requiring_tls(
        self: Arc<Self>,
        options: async_nats::ConnectOptions,
        addrs: impl async_nats::ToServerAddrs,
    ) -> Result<ServiceSubscriptions, ServiceError> {
        let client = TlsRequiredClient::connect(options, addrs).await?;
        self.subscribe_over_tls(client).await
    }

    /// Subscribes `client`, which requires TLS, to the request subjects, so a broker that signs grants can share the
    /// one connection it also reads its stores and registrations over.
    pub async fn subscribe_over_tls(
        self: Arc<Self>,
        client: TlsRequiredClient,
    ) -> Result<ServiceSubscriptions, ServiceError> {
        self.subscribe_over(client.client().clone(), Some(ConfidentialHop::nats_tls()))
            .await
    }

    /// Subscribes and waits until the server has the subscriptions, so a request sent afterwards is never answered
    /// with no responders.
    async fn subscribe_over(
        self: Arc<Self>,
        client: async_nats::Client,
        hop: Option<ConfidentialHop>,
    ) -> Result<ServiceSubscriptions, ServiceError> {
        let issue = client.subscribe(ISSUE_SUBJECT).await?;
        let revoke = client.subscribe(REVOKE_SUBJECT).await?;
        let rotate = client.subscribe(ROTATE_SUBJECT).await?;
        let grant = client.subscribe(GRANT_SUBJECT).await?;
        client.flush().await?;
        Ok(ServiceSubscriptions::new(
            self, client, hop, issue, revoke, rotate, grant,
        ))
    }
}
