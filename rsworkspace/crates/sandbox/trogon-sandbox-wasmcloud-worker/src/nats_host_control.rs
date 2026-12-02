use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_nats::HeaderMap;
use async_trait::async_trait;
use futures::StreamExt;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::task::JoinHandle;
use trogon_nats::{RequestClient, SubscribeClient};

use crate::attempt_files;
use crate::constants::{HOST_HEARTBEAT_SUBJECT, NATS_REQUEST_DEADLINE, NATS_START_DEADLINE};
use crate::host_roster::HostRoster;
use crate::washlet::{
    HostHeartbeat, Workload, WorkloadStartRequest, WorkloadStartResponse, WorkloadState as WireState, WorkloadStatus,
    WorkloadStatusRequest, WorkloadStatusResponse, WorkloadStopRequest, WorkloadStopResponse,
};
use crate::{
    HostControl, HostControlError, HostIncarnation, HostSelection, WorkloadEntry, WorkloadOwnership,
    WorkloadRenderInput, WorkloadState, WorkloadStatus as EntryStatus,
};

enum Target {
    Pinned(String),
    Discovered(Arc<HostRoster>),
}

/// Places workloads on a wasmCloud v2 `wash host` (a washlet) through its NATS host API: JSON
/// protobuf request/reply on `runtime.host.<host_id>.workload.{start,status,stop}`.
///
/// Verified against `wash` 2.7.0. The API is keyed by a workload id and keeps no annotations and no
/// list, so:
/// - The workload id is `<worker id>.<namespace>.<name>`. Every id this control addresses embeds
///   its own worker id, which is how ownership is told without annotations.
/// - `list` is unsupported and reconciliation falls back to the ledger.
///
/// Placement is by `--host-id`, or by the most recent fresh heartbeat in a host group. A workload
/// is addressed on the host recorded before its start was sent.
pub struct NatsHostControl<C: RequestClient> {
    client: C,
    worker_id: String,
    target: Target,
    placements: Mutex<HashMap<String, String>>,
    listener: Option<JoinHandle<()>>,
    heartbeat_roster: Option<Arc<HostRoster>>,
    placement_directory: Option<PathBuf>,
}

impl<C: RequestClient> NatsHostControl<C> {
    /// Places on exactly the host `host_id`.
    pub fn pinned(
        client: C,
        worker_id: impl Into<String>,
        host_id: impl Into<String>,
    ) -> Result<Self, HostControlError> {
        let host_id = host_id.into();
        if !is_subject_token(&host_id) {
            return Err(HostControlError::InvalidSegment(host_id));
        }
        Ok(Self {
            client,
            worker_id: worker_id.into(),
            target: Target::Pinned(host_id),
            placements: Mutex::default(),
            listener: None,
            heartbeat_roster: None,
            placement_directory: None,
        })
    }

    /// Places on the host most recently heard from in `group`, within `freshness`.
    pub async fn discovered(
        client: C,
        worker_id: impl Into<String>,
        group: impl Into<String>,
        freshness: Duration,
    ) -> Result<Self, HostControlError>
    where
        C: SubscribeClient,
    {
        let roster = Arc::new(HostRoster::new(group, freshness));
        Self {
            client,
            worker_id: worker_id.into(),
            target: Target::Discovered(roster.clone()),
            placements: Mutex::default(),
            listener: None,
            heartbeat_roster: None,
            placement_directory: None,
        }
        .observe_heartbeats(roster)
        .await
    }

    pub async fn observe_pinned_host(self, freshness: Duration) -> Result<Self, HostControlError>
    where
        C: SubscribeClient,
    {
        self.observe_heartbeats(Arc::new(HostRoster::new("", freshness))).await
    }

    async fn observe_heartbeats(mut self, roster: Arc<HostRoster>) -> Result<Self, HostControlError>
    where
        C: SubscribeClient,
    {
        let mut beats = self
            .client
            .subscribe(HOST_HEARTBEAT_SUBJECT)
            .await
            .map_err(|error| HostControlError::Subscribe(Box::new(error)))?;
        let feed = roster.clone();
        self.listener = Some(tokio::spawn(async move {
            while let Some(message) = beats.next().await {
                if let Ok(heartbeat) = serde_json::from_slice::<HostHeartbeat>(&message.payload) {
                    feed.record(&heartbeat);
                }
            }
        }));
        self.heartbeat_roster = Some(roster);
        Ok(self)
    }

    /// Persists placement records in a directory reserved for this worker.
    pub fn with_placement_directory(mut self, directory: PathBuf) -> Self {
        self.placement_directory = Some(directory);
        self
    }

    /// The id this control gives the workload `name` of `namespace`.
    pub fn workload_id(&self, namespace: &str, name: &str) -> String {
        format!("{}.{namespace}.{name}", self.worker_id)
    }

    fn selection(&self) -> HostSelection {
        match &self.target {
            Target::Pinned(id) => HostSelection::Pinned(id.clone()),
            Target::Discovered(roster) => HostSelection::Group(roster.group().to_string()),
        }
    }

    async fn select_host(&self) -> Result<String, HostControlError> {
        match &self.target {
            Target::Pinned(id) => Ok(id.clone()),
            Target::Discovered(roster) => roster.pick().await.ok_or_else(|| HostControlError::NoFreshHost {
                selection: self.selection().to_string(),
                window: roster.freshness(),
            }),
        }
    }

    fn placement(&self, workload_id: &str) -> Result<Option<String>, HostControlError> {
        if let Some(directory) = &self.placement_directory
            && let Some(host) = attempt_files::read(directory, workload_id).map_err(HostControlError::Placement)?
        {
            if host.is_empty() {
                return Ok(None);
            }
            if !is_subject_token(&host) {
                return Err(HostControlError::InvalidSegment(host));
            }
            return Ok(Some(host));
        }
        Ok(self
            .placements
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(workload_id)
            .cloned())
    }

    fn explicitly_unplaced(&self, workload_id: &str) -> Result<bool, HostControlError> {
        let Some(directory) = &self.placement_directory else {
            return Ok(false);
        };
        Ok(attempt_files::read(directory, workload_id)
            .map_err(HostControlError::Placement)?
            .as_deref()
            == Some(""))
    }

    async fn place(&self, workload_id: &str) -> Result<String, HostControlError> {
        if let Some(host) = self.placement(workload_id)? {
            return Ok(host);
        }
        let host = self.select_host().await?;
        self.persist_placement(workload_id, &host)?;
        Ok(host)
    }

    fn persist_placement(&self, workload_id: &str, host: &str) -> Result<(), HostControlError> {
        if let Some(directory) = &self.placement_directory {
            attempt_files::write(directory, workload_id, host).map_err(HostControlError::Placement)?;
        }
        self.placements
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(workload_id.to_owned(), host.to_owned());
        Ok(())
    }

    async fn lookup_hosts(&self, workload_id: &str) -> Result<Vec<String>, HostControlError> {
        if let Some(host) = self.placement(workload_id)? {
            return Ok(vec![host]);
        }
        match &self.target {
            Target::Pinned(id) => Ok(vec![id.clone()]),
            Target::Discovered(roster) => {
                self.select_host().await?;
                Ok(roster.fresh_hosts())
            }
        }
    }

    fn authoritative(&self, workload_id: &str) -> Result<bool, HostControlError> {
        Ok(self.placement(workload_id)?.is_some()
            || (self.placement_directory.is_none() && matches!(self.target, Target::Pinned(_))))
    }

    async fn call<Request, Response>(
        &self,
        host: &str,
        verb: &str,
        request: &Request,
        deadline: Duration,
    ) -> Result<Response, HostControlError>
    where
        Request: Serialize,
        Response: DeserializeOwned,
    {
        let subject = format!("runtime.host.{host}.workload.{verb}");
        let payload = serde_json::to_vec(request).map_err(HostControlError::Encode)?;
        let reply = tokio::time::timeout(
            deadline,
            self.client
                .request_with_headers(subject.clone(), HeaderMap::new(), payload.into()),
        )
        .await
        .map_err(|_| HostControlError::Timeout)?
        .map_err(|error| HostControlError::Nats {
            subject,
            source: Box::new(error),
        })?;
        serde_json::from_slice(&reply.payload).map_err(HostControlError::Decode)
    }
}

impl<C: RequestClient> Drop for NatsHostControl<C> {
    fn drop(&mut self) {
        if let Some(listener) = &self.listener {
            listener.abort();
        }
    }
}

pub(crate) fn is_subject_token(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn refused(status: &WorkloadStatus) -> HostControlError {
    HostControlError::Refused {
        state: status.workload_state.as_str().to_string(),
        message: status.message.clone(),
    }
}

#[async_trait]
impl<C: RequestClient> HostControl for NatsHostControl<C> {
    fn register_workload(&self, namespace: &str, name: &str) -> Result<(), HostControlError> {
        let id = self.workload_id(namespace, name);
        if let Some(directory) = &self.placement_directory
            && attempt_files::read(directory, &id)
                .map_err(HostControlError::Placement)?
                .is_none()
        {
            attempt_files::write(directory, &id, "").map_err(HostControlError::Placement)?;
        }
        Ok(())
    }

    async fn prepare_placement(&self, namespace: &str, name: &str) -> Result<(), HostControlError> {
        self.place(&self.workload_id(namespace, name)).await?;
        Ok(())
    }

    fn forget_placement(&self, namespace: &str, name: &str) -> Result<(), HostControlError> {
        let id = self.workload_id(namespace, name);
        if let Some(directory) = &self.placement_directory {
            attempt_files::remove(directory, &id).map_err(HostControlError::Placement)?;
        }
        self.placements
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id);
        Ok(())
    }

    fn incarnation(&self, namespace: &str, name: &str) -> Option<HostIncarnation> {
        let host = self.placement(&self.workload_id(namespace, name)).ok().flatten()?;
        let started_at = self
            .heartbeat_roster
            .as_ref()
            .and_then(|roster| roster.started_at(&host));
        Some(HostIncarnation { host, started_at })
    }

    fn has_restarted(&self, incarnation: &HostIncarnation) -> bool {
        incarnation.started_at.as_ref().is_some_and(|start| {
            self.heartbeat_roster
                .as_ref()
                .and_then(|roster| roster.started_at(&incarnation.host))
                .is_some_and(|current| &current != start)
        })
    }

    async fn apply(&self, input: &WorkloadRenderInput<'_>) -> Result<(), HostControlError> {
        let workload = Workload::render(input);
        let workload_id = self.workload_id(&workload.namespace, &workload.name);
        let host = self.place(&workload_id).await?;
        let request = WorkloadStartRequest { workload, workload_id };
        let response: WorkloadStartResponse = self.call(&host, "start", &request, NATS_START_DEADLINE).await?;
        match response.workload_status.workload_state {
            WireState::Running | WireState::Starting | WireState::Completed => Ok(()),
            _ => Err(refused(&response.workload_status)),
        }
    }

    async fn get(&self, namespace: &str, name: &str) -> Result<Option<WorkloadEntry>, HostControlError> {
        let workload_id = self.workload_id(namespace, name);
        if self.explicitly_unplaced(&workload_id)? {
            return Ok(None);
        }
        let authoritative = self.authoritative(&workload_id)?;
        let hosts = self.lookup_hosts(&workload_id).await?;
        let request = WorkloadStatusRequest {
            workload_id: workload_id.clone(),
        };
        let replies = futures::future::join_all(
            hosts
                .iter()
                .map(|host| self.call::<_, WorkloadStatusResponse>(host, "status", &request, NATS_REQUEST_DEADLINE)),
        )
        .await;
        let mut failure = None;
        let mut occupied = Vec::new();
        for (host, reply) in hosts.iter().zip(replies) {
            match reply {
                Ok(response) if response.workload_status.workload_state != WireState::NotFound => {
                    occupied.push((host, response.workload_status.workload_state));
                }
                Ok(_) => {}
                Err(error) => failure = Some(error),
            }
        }
        if let Some((host, state)) = occupied.first() {
            // A unique observed placement can subsequently confirm absence on the same host.
            if !authoritative && failure.is_none() && occupied.len() == 1 {
                self.persist_placement(&workload_id, host)?;
            }
            return Ok(Some(WorkloadEntry {
                namespace: namespace.to_string(),
                name: name.to_string(),
                annotations: Default::default(),
                status: EntryStatus::of_state(WorkloadState::from(*state)),
                ownership: WorkloadOwnership::ByConstruction,
            }));
        }
        if let Some(error) = failure {
            return Err(error);
        }
        if authoritative {
            Ok(None)
        } else {
            Err(HostControlError::UnknownPlacement(workload_id))
        }
    }

    async fn delete(&self, namespace: &str, name: &str) -> Result<(), HostControlError> {
        let workload_id = self.workload_id(namespace, name);
        if self.explicitly_unplaced(&workload_id)? {
            return Ok(());
        }
        let hosts = self.lookup_hosts(&workload_id).await?;
        let request = WorkloadStopRequest { workload_id };
        let replies = futures::future::join_all(
            hosts
                .iter()
                .map(|host| self.call::<_, WorkloadStopResponse>(host, "stop", &request, NATS_REQUEST_DEADLINE)),
        )
        .await;
        for reply in replies {
            let response = reply?;
            if response.workload_status.workload_state == WireState::Error {
                return Err(refused(&response.workload_status));
            }
        }
        Ok(())
    }

    async fn list(&self, _namespace: &str) -> Result<Vec<WorkloadEntry>, HostControlError> {
        Err(HostControlError::ListUnsupported)
    }
}
