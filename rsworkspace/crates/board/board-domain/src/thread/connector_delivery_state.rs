use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::{
    ConnectorCopy, ConnectorDelivery, ConnectorDeliveryAction, ConnectorFiles, ConnectorSyncCause, ConnectorTarget,
    ConnectorTargetKind, ThreadError,
};
use crate::principal_id::PrincipalId;

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ConnectorDeliveryState(BTreeMap<PrincipalId, OwnerState>);

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
struct OwnerState {
    targets: BTreeMap<ConnectorTarget, TargetState>,
    external: BTreeMap<ConnectorTarget, ConnectorTarget>,
    messages: BTreeMap<String, BTreeMap<ConnectorTarget, CopyState>>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct TargetState {
    kind: ConnectorTargetKind,
    cause: ConnectorSyncCause,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct CopyState {
    message_receipt: Option<(ConnectorCopy, ConnectorFiles)>,
    file_receipt: Option<ConnectorFiles>,
    failed_receipt: Option<String>,
    external: Option<ConnectorCopy>,
    files: ConnectorFiles,
    error: Option<String>,
}

impl Default for CopyState {
    fn default() -> Self {
        Self {
            message_receipt: None,
            file_receipt: None,
            failed_receipt: None,
            external: None,
            files: ConnectorFiles::unspecified(),
            error: None,
        }
    }
}

impl ConnectorDeliveryState {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn targets(&self, owner: &PrincipalId) -> BTreeMap<ConnectorTarget, ConnectorTargetKind> {
        self.0
            .get(owner)
            .map(|state| {
                state
                    .targets
                    .iter()
                    .map(|(target, state)| (target.clone(), state.kind))
                    .collect()
            })
            .unwrap_or_default()
    }
    pub fn external(&self, owner: &PrincipalId) -> BTreeMap<ConnectorTarget, ConnectorTarget> {
        let Some(state) = self.0.get(owner) else {
            return BTreeMap::new();
        };
        let mut targets: BTreeMap<_, _> = state
            .targets
            .iter()
            .filter(|(_, state)| state.kind == ConnectorTargetKind::Thread)
            .map(|(target, _)| (target.clone(), target.clone()))
            .collect();
        targets.extend(state.external.clone());
        targets
    }
    pub fn copies(
        &self,
        owner: &PrincipalId,
        message: &str,
    ) -> BTreeMap<ConnectorTarget, (ConnectorCopy, ConnectorFiles)> {
        self.0
            .get(owner)
            .and_then(|state| state.messages.get(message))
            .map(|copies| {
                copies
                    .iter()
                    .filter_map(|(target, state)| {
                        state
                            .external
                            .clone()
                            .map(|copy| (target.clone(), (copy, state.files.clone())))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    pub fn files(&self, owner: &PrincipalId, message: &str, target: &ConnectorTarget) -> Option<&ConnectorFiles> {
        self.0
            .get(owner)?
            .messages
            .get(message)?
            .get(target)
            .map(|state| &state.files)
    }
    pub fn failures(&self, owner: &PrincipalId, message: &str) -> BTreeMap<ConnectorTarget, String> {
        self.0
            .get(owner)
            .and_then(|state| state.messages.get(message))
            .map(|copies| {
                copies
                    .iter()
                    .filter_map(|(target, state)| state.error.clone().map(|error| (target.clone(), error)))
                    .collect()
            })
            .unwrap_or_default()
    }
    pub fn apply(&mut self, message: &str, delivery: &ConnectorDelivery) -> Result<bool, ThreadError> {
        let state = self.0.entry(delivery.owner().clone()).or_default();
        let target = delivery.target();
        if let ConnectorDeliveryAction::Thread { target_kind, cause } = delivery.action() {
            if state.targets.contains_key(target) {
                return Ok(false);
            }
            state.targets.insert(
                target.clone(),
                TargetState {
                    kind: *target_kind,
                    cause: *cause,
                },
            );
            return Ok(true);
        }
        let copy = state
            .messages
            .entry(message.to_owned())
            .or_default()
            .entry(target.clone())
            .or_default();
        match delivery.action() {
            ConnectorDeliveryAction::Message { external, files } => {
                if let Some(saved) = &copy.message_receipt {
                    if saved != &(external.clone(), files.clone()) {
                        return Err(ThreadError::KeyConflict);
                    }
                    return Ok(false);
                }
                if state
                    .external
                    .get(target)
                    .is_some_and(|saved| saved != external.thread())
                {
                    return Err(ThreadError::KeyConflict);
                }
                state.external.insert(target.clone(), external.thread().clone());
                copy.message_receipt = Some((external.clone(), files.clone()));
                copy.external = Some(external.clone());
                if !files.is_unspecified() {
                    copy.files = files.clone();
                }
                copy.error = None;
            }
            ConnectorDeliveryAction::Files { files } => {
                if let Some(saved) = &copy.file_receipt {
                    if saved != files {
                        return Err(ThreadError::KeyConflict);
                    }
                    return Ok(false);
                }
                copy.file_receipt = Some(files.clone());
                copy.files = files.clone();
            }
            ConnectorDeliveryAction::Failed { error } => {
                if let Some(saved) = &copy.failed_receipt {
                    if saved != error {
                        return Err(ThreadError::KeyConflict);
                    }
                    return Ok(false);
                }
                copy.failed_receipt = Some(error.clone());
                copy.error = Some(error.clone());
            }
            ConnectorDeliveryAction::Thread { .. } => return Err(ThreadError::Invalid("connector delivery")),
        }
        Ok(true)
    }
}
