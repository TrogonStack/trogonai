//! Production store composition for ConnectionControlService.
//!
//! `ConnectorRuntime` owns Connection history and projections;
//! `AuthorizationAttemptStore` owns one custody project's attempts. This
//! adapter exposes both through the narrow ports the control routes need.

use async_trait::async_trait;
use trogon_decider_runtime::CommandId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::connections::state::v1alpha1::Connection;

use crate::authorization_attempts::{AuthorizationAttemptState, AuthorizationAttemptStore};
use crate::connection_control::{
    AuthorizationStatusStore, ConnectionCommandRecovery, ConnectionControlError, ConnectionControlStore,
    ConnectionStatusListing,
};
use crate::connections::UpdateConnection;
use crate::consent_runtime::ConsentRuntime;
use crate::runtime::{ConnectorRuntime, RuntimeError};

#[derive(Clone)]
pub struct ConnectionControlRuntime {
    connections: ConnectorRuntime,
    attempts: AuthorizationAttemptStore,
}

impl ConnectionControlRuntime {
    pub fn new(connections: ConnectorRuntime, attempts: AuthorizationAttemptStore) -> Self {
        Self { connections, attempts }
    }

    pub fn from_consent_runtime(runtime: &ConsentRuntime) -> Self {
        Self {
            connections: runtime.connections().clone(),
            attempts: runtime.attempts().clone(),
        }
    }

    pub fn connections(&self) -> &ConnectorRuntime {
        &self.connections
    }

    pub fn attempts(&self) -> &AuthorizationAttemptStore {
        &self.attempts
    }
}

impl ConnectionControlStore for ConnectionControlRuntime {
    type Error = RuntimeError;

    async fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> Result<Option<(Connection, u64)>, Self::Error> {
        let (state, revision) = self.connections.load_connection(parent, connection_id).await?;
        Ok(state.present().cloned().zip(revision))
    }

    async fn update_connection(&self, command: UpdateConnection, expected_revision: u64) -> Result<u64, Self::Error> {
        self.connections.update_connection(&command, expected_revision).await
    }
}

#[async_trait]
impl ConnectionCommandRecovery for ConnectionControlRuntime {
    async fn update_connection_with_command_id(
        &self,
        command_id: CommandId,
        command: UpdateConnection,
        expected_revision: u64,
    ) -> Result<u64, ConnectionControlError> {
        self.connections
            .update_connection_with_command_id(&command, expected_revision, command_id)
            .await
            .map_err(|error| match error {
                RuntimeError::CommandConflict => ConnectionControlError::IdempotencyConflict,
                error => ConnectionControlError::Unavailable(error.to_string()),
            })
    }

    async fn recover_connection_command(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
        command_id: CommandId,
        command: &UpdateConnection,
        expected_revision: u64,
    ) -> Result<Option<u64>, ConnectionControlError> {
        match self
            .connections
            .recover_connection_command(parent, connection_id, command_id, command, Some(expected_revision))
            .await
        {
            Ok(revision) => Ok(revision),
            Err(RuntimeError::CommandConflict) => Err(ConnectionControlError::IdempotencyConflict),
            Err(error) => Err(ConnectionControlError::Unavailable(error.to_string())),
        }
    }
}

#[async_trait]
impl AuthorizationStatusStore for ConnectionControlRuntime {
    async fn load_authorization_attempt(
        &self,
        _parent: &types::ProjectResourceParent,
        attempt_id: &str,
    ) -> Result<Option<(AuthorizationAttemptState, u64)>, ConnectionControlError> {
        let (state, revision) = self
            .attempts
            .load(attempt_id)
            .await
            .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))?;
        Ok(revision.map(|revision| (state, revision)))
    }
}

#[async_trait]
impl ConnectionStatusListing for ConnectionControlRuntime {
    async fn list_connections(
        &self,
        parent: &types::ProjectResourceParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<(Connection, u64)>, Option<String>), ConnectionControlError> {
        let (resources, next) = self
            .connections
            .list_connections(parent, page_size, page_token)
            .await
            .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))?;
        let mut connections = Vec::with_capacity(resources.len());
        for resource in resources {
            let revision = resource.stream_revision;
            let connection = resource
                .state
                .into_option()
                .ok_or_else(|| ConnectionControlError::Internal("connection projection has no state".to_owned()))?;
            connections.push((connection, revision));
        }
        Ok((connections, next))
    }
}
