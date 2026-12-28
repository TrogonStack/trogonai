use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use grpc_nats_micro::ContentType;
use rmcp::ServiceExt;
use rmcp::service::RoleServer;
use rmcp::transport::IntoTransport;
use tokio_util::sync::CancellationToken;
use trogon_peer_nats::{PeerRequester, PeerRpcClient};
use trogon_team_rpc::{ChannelRpcClient, JobRpcClient, WorkRpcClient};

use crate::availability_observation::AvailabilityObservation;
use crate::backend::{
    AcknowledgePeerBatch, DetachPeer, EnrollPeer, HeartbeatPeer, PreparePeerBatch, ReadPeerMessageStatus,
    ReadPeerRoster, SendPeerMessage,
};
use crate::observed_transport::ObservedTransport;
use crate::peer_mcp::PeerMcp;
use crate::rpc_peer_backend::RpcPeerBackend;
use crate::runtime_config::RuntimeConfig;
use crate::runtime_error::RuntimeError;
use crate::team_host::{TeamToolHost, TeamTools};

pub async fn run_stdio<F: Future<Output = ()> + Send>(config: RuntimeConfig, shutdown: F) -> Result<(), RuntimeError> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let client = tokio::time::timeout_at(deadline, trogon_nats::connect(config.nats(), Duration::from_secs(2)))
        .await
        .map_err(|_| RuntimeError::StartupDeadline)?
        .map_err(RuntimeError::Connect)?;
    tokio::time::timeout_at(deadline, client.flush())
        .await
        .map_err(|_| RuntimeError::StartupDeadline)?
        .map_err(|error| RuntimeError::ConnectReady(Box::new(error)))?;
    let rpc = PeerRpcClient::new(
        PeerRequester::new(client.clone(), config.requester().clone()),
        ContentType::Protobuf,
    );
    let backend = RpcPeerBackend::new(rpc);
    let connector = config.connector_input();
    let transport = crate::stdio_transport::native_stdio().map_err(RuntimeError::Stdio)?;
    let availability = config.availability();
    let result = if config.team_channel_tools() || config.team_work_tools() || config.team_job_tools() {
        let scope = config
            .team_scope()
            .cloned()
            .ok_or(RuntimeError::Configure(crate::PeerMcpError::UnsupportedTool))?;
        let channel = config
            .team_channel_tools()
            .then(|| ChannelRpcClient::new(client.clone(), config.requester().clone()));
        let work = config
            .team_work_tools()
            .then(|| WorkRpcClient::new(client.clone(), config.requester().clone()));
        let job = config
            .team_job_tools()
            .then(|| JobRpcClient::new(client.clone(), config.requester().clone()));
        let adapter = Arc::new(
            PeerMcp::with_team(backend, connector, TeamTools::new(scope, channel, work, job))
                .map_err(RuntimeError::Configure)?,
        );
        serve_connector(adapter, transport, availability, shutdown).await
    } else {
        let adapter = Arc::new(PeerMcp::new(backend, connector).map_err(RuntimeError::Configure)?);
        serve_connector(adapter, transport, availability, shutdown).await
    };
    let _drained = tokio::time::timeout(Duration::from_secs(1), client.drain()).await;
    result
}

pub async fn serve_connector<B, Team, T, E, A, F>(
    adapter: Arc<PeerMcp<B, Team>>,
    transport: T,
    availability: AvailabilityObservation,
    shutdown: F,
) -> Result<(), RuntimeError>
where
    B: EnrollPeer
        + PreparePeerBatch
        + ReadPeerRoster
        + SendPeerMessage
        + ReadPeerMessageStatus
        + AcknowledgePeerBatch
        + HeartbeatPeer
        + DetachPeer,
    Team: TeamToolHost,
    T: IntoTransport<RoleServer, E, A>,
    E: std::error::Error + Send + Sync + 'static,
    F: Future<Output = ()> + Send,
{
    tokio::pin!(shutdown);
    let cancellation = CancellationToken::new();
    let closed = CancellationToken::new();
    let transport = ObservedTransport::new(transport.into_transport(), closed.clone());
    let service = tokio::select! {
        biased;
        _ = &mut shutdown => return adapter.shutdown().await.map_err(RuntimeError::Connector),
        service = adapter.clone().serve_with_ct(transport, cancellation.clone()) => service.map_err(|error| RuntimeError::Initialize(Box::new(error)))?,
    };
    let waiting = service.waiting();
    tokio::pin!(waiting);
    let completed = {
        let heartbeat = adapter.run_heartbeat(availability);
        tokio::pin!(heartbeat);
        tokio::select! {
            biased;
            _ = &mut shutdown => None,
            _ = closed.cancelled() => None,
            result = &mut waiting => Some(result),
            _ = &mut heartbeat => tokio::select! {
                biased;
                _ = &mut shutdown => None,
                _ = closed.cancelled() => None,
                result = &mut waiting => Some(result),
            },
        }
    };
    cancellation.cancel();
    let detached = adapter.shutdown().await;
    let result = match completed {
        Some(result) => result.map_err(RuntimeError::Shutdown).map(|_| ()),
        None => tokio::time::timeout(Duration::from_secs(1), &mut waiting)
            .await
            .map_err(|_| RuntimeError::ShutdownDeadline)?
            .map_err(RuntimeError::Shutdown)
            .map(|_| ()),
    };
    detached.map_err(RuntimeError::Connector)?;
    result
}
