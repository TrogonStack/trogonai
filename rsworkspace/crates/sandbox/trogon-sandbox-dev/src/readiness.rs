use std::time::Duration;

use async_nats::client::RequestErrorKind;
use bytes::Bytes;
use futures::StreamExt;
use trogon_sandbox_contract::{GetAccountLimitsRequest, GetAccountLimitsResponse, TenantId};
use trogon_sandbox_protocol::subjects::TENANT_LIMITS_REQUEST;

use crate::DevError;

/// Waits until a TCP connection to `addr` succeeds. `hint` is appended to the error.
pub async fn wait_for_tcp(
    service: &'static str,
    addr: &str,
    timeout: Duration,
    hint: &'static str,
) -> Result<(), DevError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(DevError::NotListening {
                service,
                addr: addr.to_owned(),
                timeout,
                hint,
            });
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Waits until the broker answers a tenant limits request for `tenant`.
pub async fn wait_for_broker(nats_url: &str, tenant: &TenantId, timeout: Duration) -> Result<(), DevError> {
    wait_for_broker_with_headers(nats_url, tenant, timeout, async_nats::HeaderMap::new()).await
}

pub async fn wait_for_authenticated_broker(
    nats_url: &str,
    tenant: &TenantId,
    timeout: Duration,
    token: &trogon_sandbox_auth::BearerToken,
) -> Result<(), DevError> {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Authorization", format!("Bearer {}", token.expose_secret()).as_str());
    wait_for_broker_with_headers(nats_url, tenant, timeout, headers).await
}

async fn wait_for_broker_with_headers(
    nats_url: &str,
    tenant: &TenantId,
    timeout: Duration,
    headers: async_nats::HeaderMap,
) -> Result<(), DevError> {
    let deadline = tokio::time::Instant::now() + timeout;
    let client = tokio::time::timeout_at(deadline, async_nats::connect(nats_url))
        .await
        .map_err(|_| DevError::BrokerDeadline)?
        .map_err(DevError::NatsConnect)?;
    let payload = Bytes::from(
        serde_json::to_vec(&GetAccountLimitsRequest { tenant: tenant.clone() })
            .map_err(DevError::EncodeBrokerRequest)?,
    );
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(DevError::BrokerDeadline);
        }
        let reply = tokio::time::timeout_at(
            deadline,
            client.request_with_headers(TENANT_LIMITS_REQUEST, headers.clone(), payload.clone()),
        )
        .await
        .map_err(|_| DevError::BrokerDeadline)?;
        match reply {
            Ok(reply) => {
                return match serde_json::from_slice::<GetAccountLimitsResponse>(&reply.payload)
                    .map_err(DevError::InvalidBrokerResponse)?
                {
                    GetAccountLimitsResponse::Limits { .. } => Ok(()),
                    GetAccountLimitsResponse::Denied(_) => Err(DevError::BrokerRefused),
                };
            }
            Err(error) if error.kind() == RequestErrorKind::NoResponders => {
                tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + Duration::from_millis(100))).await;
            }
            Err(error) => return Err(DevError::BrokerRequest(error)),
        }
    }
}

/// Every worker's heartbeat subject. The broker routes a lease only to a worker it has heard a heartbeat from, and a
/// worker starts heartbeating after it has opened intake (the point it logs "worker ready"), so the first message
/// here is the signal that a lease made now has somewhere to go.
const WORKER_HEARTBEAT_SUBJECTS: &str = "sandbox.worker.heartbeat.>";

/// A subscription to worker heartbeats. Subscribe before the worker starts: a heartbeat published earlier is lost.
pub struct WorkerHeartbeats {
    _client: async_nats::Client,
    subscriber: async_nats::Subscriber,
}

impl WorkerHeartbeats {
    pub async fn subscribe(nats_url: &str) -> Result<Self, DevError> {
        let client = async_nats::connect(nats_url).await.map_err(DevError::NatsConnect)?;
        let subscriber = client
            .subscribe(WORKER_HEARTBEAT_SUBJECTS)
            .await
            .map_err(DevError::WorkerSubscribe)?;
        Ok(Self {
            _client: client,
            subscriber,
        })
    }

    /// Waits for the first heartbeat of any worker, or until `timeout` passes.
    pub async fn wait_for_worker(mut self, timeout: Duration) -> Result<(), DevError> {
        match tokio::time::timeout(timeout, self.subscriber.next()).await {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err(DevError::WorkerHeartbeatsClosed),
            Err(_) => Err(DevError::WorkerDeadline { timeout }),
        }
    }
}
