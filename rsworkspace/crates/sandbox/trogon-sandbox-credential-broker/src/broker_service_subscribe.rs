use std::sync::Arc;

use trogon_workload_identity::ConfidentialHop;

use crate::constants::{GRANT_SUBJECT, ISSUE_SUBJECT, REVOKE_SUBJECT, ROTATE_SUBJECT};
use crate::{BrokerService, ServiceError, ServiceSubscriptions};

impl BrokerService {
    /// Subscribes to the request subjects and waits until the server has them, so a request sent afterwards is
    /// never answered with no responders. Grant requests are accepted only when the server requires TLS
    /// ([`ConfidentialHop::nats_tls_required`]).
    pub async fn subscribe(self: Arc<Self>, client: async_nats::Client) -> Result<ServiceSubscriptions, ServiceError> {
        let issue = client.subscribe(ISSUE_SUBJECT).await?;
        let revoke = client.subscribe(REVOKE_SUBJECT).await?;
        let rotate = client.subscribe(ROTATE_SUBJECT).await?;
        let grant = client.subscribe(GRANT_SUBJECT).await?;
        client.flush().await?;
        let hop = ConfidentialHop::nats_tls_required(client.server_info().tls_required);
        Ok(ServiceSubscriptions::new(
            self, client, hop, issue, revoke, rotate, grant,
        ))
    }
}
