//! Runtime host for the connections-service NATS endpoints.
//!
//! The deployment composition root constructs the scoped control APIs and the
//! callback ingress. This module owns their process lifetime and starts them
//! under one shutdown boundary. It deliberately accepts the already-built
//! ingress instead of opening credential or state stores itself, which keeps
//! token custody outside connector-control.

use std::sync::Arc;

use async_nats::Client;
use futures::Future;

use crate::authorization_attempts::callback_transport::{
    CallbackCallerRegistry, CallbackHandoffHandler, CallbackHandoffServer, CallbackHandoffServerError,
    CallbackReceiverXkey,
};
use crate::transport::{ConnectionControlApi, ConnectionStatusApi, RequestAuthenticator, serve_connection_control};

#[derive(Debug, thiserror::Error)]
pub enum ConnectorHostError {
    #[error("connection-control NATS service could not start: {0}")]
    Control(#[from] grpc_nats_micro::ServeError),
    #[error("callback handoff host could not start or stopped: {0}")]
    Callback(#[from] CallbackHandoffServerError),
}

type HostMarker<A, S, Auth> = std::marker::PhantomData<fn() -> (A, S, Auth)>;

/// Dependencies and routing used to bind a connections host.
pub struct ConnectorHostBindings<I, D, A, S, Auth> {
    pub subject_prefix: String,
    pub control_api: Arc<A>,
    pub status_api: Arc<S>,
    pub authenticator: Arc<Auth>,
    pub ingress: I,
    pub callers: D,
    pub receiver: CallbackReceiverXkey,
    pub max_callback_in_flight: usize,
}

/// The process-level host for one tenant-scoped connections service.
///
/// `control` and `callback` must be built from the same project-scoped stores
/// and tenant routes. The host never receives a token and never constructs a
/// secrets-service client. A deployment may add other connector-control NATS
/// services beside this host using the same client and shutdown token.
pub struct ConnectorHost<I, D, A, S, Auth> {
    callback: CallbackHandoffServer<I, D>,
    control: async_nats::service::Service,
    _marker: HostMarker<A, S, Auth>,
}

impl<I, D, A, S, Auth> ConnectorHost<I, D, A, S, Auth>
where
    I: CallbackHandoffHandler + 'static,
    D: CallbackCallerRegistry + 'static,
    A: ConnectionControlApi + 'static,
    S: ConnectionStatusApi + 'static,
    Auth: RequestAuthenticator + 'static,
{
    /// Binds the sealed callback receiver and the ConnectionControlService.
    ///
    /// The callback subscription is flushed before this returns, so an OAuth
    /// gateway can safely send a handoff immediately after binding succeeds.
    pub async fn bind(
        client: Client,
        bindings: ConnectorHostBindings<I, D, A, S, Auth>,
    ) -> Result<Self, ConnectorHostError> {
        let ConnectorHostBindings {
            subject_prefix,
            control_api,
            status_api,
            authenticator,
            ingress,
            callers,
            receiver,
            max_callback_in_flight,
        } = bindings;
        let callback =
            CallbackHandoffServer::bind(client.clone(), ingress, callers, receiver, max_callback_in_flight).await?;
        let control =
            serve_connection_control(&client, &subject_prefix, control_api, status_api, authenticator).await?;
        Ok(Self {
            callback,
            control,
            _marker: std::marker::PhantomData,
        })
    }

    /// Runs both endpoints until shutdown, draining callback requests that
    /// were admitted before shutdown.
    pub async fn run(self, shutdown: impl Future<Output = ()> + Send) -> Result<(), ConnectorHostError> {
        let Self { callback, control, .. } = self;
        let result = callback.run(shutdown).await;
        drop(control);
        result.map_err(Into::into)
    }
}
