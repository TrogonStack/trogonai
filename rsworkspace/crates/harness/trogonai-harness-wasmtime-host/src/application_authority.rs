//! Trusted embedding commands and provider-issued scheduler provenance.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use trogonai_harness_agent::subagent_execution::tool_host_runtime::managed::ManagedChildRequest;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_contracts::provider::StreamEvent;
use trogonai_harness_permissions::PromptAnswer;
use trogonai_harness_subagent::communication::Approval;
use trogonai_harness_types::operation::{BoundOperationId, OperationAuthority, OperationSource};
use trogonai_harness_types::{ProviderId, SessionId, ToolCall};

use crate::core::trogonstack::trogonai::session_store::SessionError;
use crate::{AdmissionError, HostState, StoreScope};

mod constants;
use constants::{CALL_LIFETIME, MAX_CALLS};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct ProviderStreamId(pub(crate) u64);

#[derive(Clone, Debug)]
pub(crate) struct ProviderCall {
    pub call: ToolCall,
    pub mode: PermissionMode,
    pub route: ProviderId,
    issued: Instant,
    issuance: Option<String>,
    binding: Option<(String, SessionId, u8)>,
}

#[derive(Default)]
pub(crate) struct ApplicationAuthority {
    mode: PermissionMode,
    calls: HashMap<(ProviderStreamId, String), ProviderCall>,
    startups: HashMap<SessionId, ManagedChildRequest>,
}

pub(crate) struct PreparedReservations {
    retired: HashSet<(ProviderStreamId, String)>,
    issued: Vec<((ProviderStreamId, String), String)>,
}
impl std::fmt::Debug for ApplicationAuthority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApplicationAuthority")
            .field("mode", &self.mode)
            .field("calls", &self.calls.len())
            .field("startups", &self.startups.len())
            .finish()
    }
}
impl ApplicationAuthority {
    pub(crate) fn observe(
        &mut self,
        stream: ProviderStreamId,
        route: ProviderId,
        event: &StreamEvent,
    ) -> Result<(), AdmissionError> {
        let StreamEvent::Finished(completion) = event else {
            return Ok(());
        };
        self.calls.retain(|_, held| held.issued.elapsed() < CALL_LIFETIME);
        let mut relevant = HashMap::new();
        for call in completion.tool_calls.iter().filter(|call| {
            call.name.as_str() == "subagent"
                && matches!(call.provenance, trogonai_harness_types::chat::Provenance::Local)
        }) {
            if call.arguments_json.len() > 512 * 1024 {
                return Err(AdmissionError::Capacity);
            }
            if relevant.insert(call.id.as_str(), call).is_some_and(|held| held != call)
                || self
                    .calls
                    .get(&(stream, call.id.as_str().to_owned()))
                    .is_some_and(|held| held.call != *call)
            {
                return Err(AdmissionError::RootMismatch);
            }
        }
        let fresh = relevant
            .keys()
            .filter(|id| !self.calls.contains_key(&(stream, (**id).to_owned())))
            .count();
        if self.calls.len().saturating_add(fresh) > MAX_CALLS {
            return Err(AdmissionError::Capacity);
        }
        for (id, call) in relevant {
            self.calls
                .entry((stream, id.to_owned()))
                .or_insert_with(|| ProviderCall {
                    call: call.clone(),
                    mode: self.mode,
                    route,
                    issued: Instant::now(),
                    issuance: None,
                    binding: None,
                });
        }
        Ok(())
    }

    pub(crate) fn prepare_reservations(
        &self,
        current: &trogonai_harness_subagent::create_store::Record,
        next: &trogonai_harness_subagent::create_store::Record,
    ) -> Result<PreparedReservations, AdmissionError> {
        if next.identity_epoch_high < current.identity_epoch_high
            || next.model_epoch_high < current.model_epoch_high
            || next.human_epoch_high < current.human_epoch_high
            || next.model_replay_floor < current.model_replay_floor
            || next.human_replay_floor < current.human_replay_floor
            || next.generation < current.generation
            || (current.legacy_replay_closed && !next.legacy_replay_closed)
        {
            return Err(AdmissionError::RootMismatch);
        }
        let mut outstanding = HashSet::new();
        for operation in &next.outstanding_operations {
            let Some(bound) = BoundOperationId::parse(operation.as_str()) else {
                return Err(AdmissionError::RootMismatch);
            };
            if bound.authority() != OperationAuthority::Manager
                || !outstanding.insert((bound.source(), bound.digest().to_owned()))
                || (!current.has_outstanding(operation)
                    && (bound.epoch() <= current.identity_epoch_high || bound.epoch() > next.identity_epoch_high))
            {
                return Err(AdmissionError::RootMismatch);
            }
        }
        for entry in &next.entries {
            if current.entries.contains(entry) {
                continue;
            }
            if BoundOperationId::parse(entry.operation_id.as_str())
                .is_some_and(|bound| bound.authority() == OperationAuthority::Manager)
                && !current.has_outstanding(&entry.operation_id)
            {
                return Err(AdmissionError::RootMismatch);
            }
        }
        let retired = self
            .calls
            .iter()
            .filter_map(|(key, call)| {
                let retained = call.issued.elapsed() < CALL_LIFETIME
                    && call.issuance.as_ref().is_none_or(|operation| {
                        next.outstanding_operations
                            .iter()
                            .any(|held| held.as_str() == operation)
                    });
                (!retained).then(|| key.clone())
            })
            .collect::<HashSet<_>>();
        let mut issued = Vec::new();
        for operation in &next.outstanding_operations {
            if current.has_outstanding(operation) {
                continue;
            }
            let Some(bound) = BoundOperationId::parse(operation.as_str()) else {
                continue;
            };
            if bound.source() != OperationSource::Model {
                continue;
            }
            let mut matching = self.calls.iter().filter(|(key, call)| {
                !retired.contains(*key) && call.issuance.is_none() && bound.matches_invocation(call.call.id.as_str())
            });
            let selected = matching.next();
            if matching.next().is_some() {
                return Err(AdmissionError::RootMismatch);
            }
            if let Some((key, _)) = selected {
                issued.push((key.clone(), operation.as_str().to_owned()));
            }
        }
        Ok(PreparedReservations { retired, issued })
    }

    pub(crate) fn reservations_committed(&mut self, prepared: PreparedReservations) {
        self.calls.retain(|key, _| !prepared.retired.contains(key));
        for (key, operation) in prepared.issued {
            if let Some(call) = self.calls.get_mut(&key)
                && call.issuance.is_none()
            {
                call.issuance = Some(operation);
            }
        }
    }
    pub(crate) fn startup(&mut self, request: ManagedChildRequest) -> Result<(), AdmissionError> {
        if self.startups.len() == MAX_CALLS && !self.startups.contains_key(&request.child) {
            return Err(AdmissionError::Capacity);
        }
        self.startups.insert(request.child.clone(), request);
        Ok(())
    }
    pub(crate) fn scheduler_committed(
        &mut self,
        reservations: &trogonai_harness_subagent::create_store::Record,
        registry: &trogonai_harness_subagent::child_state::Registry,
    ) {
        self.startups.retain(|id, request| {
            reservations
                .outstanding_operations
                .iter()
                .any(|operation| operation.as_str() == request.work)
                || registry.children.iter().any(|child| {
                    &child.id == id
                        && child.active.as_ref().is_some_and(|active| {
                            active.id == request.work
                                && active.permission_mode == request.permission_mode
                                && active.request_fingerprint
                                    == trogonai_harness_subagent::model_contract::request_fingerprint(&request.request)
                        })
                })
        });
    }
    pub(crate) fn validate_startup(&self, request: &mut ManagedChildRequest) -> Result<(), AdmissionError> {
        let Some(expected) = self.startups.get(&request.child) else {
            return if self.calls.values().any(|call| {
                call.binding
                    .as_ref()
                    .is_some_and(|(_, child, _)| child == &request.child)
            }) {
                Err(AdmissionError::RootMismatch)
            } else {
                Ok(())
            };
        };
        if request.parent != expected.parent
            || request.child != expected.child
            || request.work != expected.work
            || request.defaults != expected.defaults
            || request.request != expected.request
            || request.permission_mode != expected.permission_mode
        {
            return Err(AdmissionError::RootMismatch);
        }
        request.timestamp = expected.timestamp;
        Ok(())
    }
    pub(crate) fn bound_child(&self, operation: &str) -> Option<SessionId> {
        self.calls.values().find_map(|call| {
            call.binding
                .as_ref()
                .filter(|(held, _, _)| held == operation)
                .map(|(_, child, _)| child.clone())
        })
    }
    pub(crate) fn operation(
        &mut self,
        kind: u8,
        operation: &str,
        child: &SessionId,
    ) -> Result<ProviderCall, AdmissionError> {
        let bound = BoundOperationId::parse(operation).ok_or(AdmissionError::RootMismatch)?;
        if bound.source() != OperationSource::Model {
            return Err(AdmissionError::RootMismatch);
        }
        let call = self
            .calls
            .values_mut()
            .find(|call| call.issuance.as_deref() == Some(operation) && bound.matches_invocation(call.call.id.as_str()))
            .ok_or(AdmissionError::RootMismatch)?;
        if call.issued.elapsed() >= CALL_LIFETIME || call.call.name.as_str() != "subagent" {
            return Err(AdmissionError::RootMismatch);
        }
        let binding = (operation.to_owned(), child.clone(), kind);
        if call.binding.as_ref().is_some_and(|held| held != &binding) {
            return Err(AdmissionError::RootMismatch);
        }
        call.binding = Some(binding);
        Ok(call.clone())
    }
}

/// An exact canonical approval offered to an embedding client for review.
/// Its origin and expiry cannot be supplied by a component.
#[derive(Clone, Debug)]
pub struct PendingApproval {
    scope: StoreScope,
    approval: Approval,
    issued: Instant,
    consumed: Arc<AtomicBool>,
}
impl PendingApproval {
    /// The complete scope, fingerprints, work identity and Always grant offer to display.
    #[must_use]
    pub const fn approval(&self) -> &Approval {
        &self.approval
    }
}

/// Host-owned client interface retained alongside a running core or embedded guest.
/// This handle is never exported through WIT.
#[derive(Clone)]
pub struct ApplicationClient {
    policy: Arc<dyn crate::HostPolicy>,
    sessions: Arc<dyn crate::SessionBackend>,
    scope: StoreScope,
}
impl ApplicationClient {
    /// Read the exact canonical permission offers to present to the person.
    pub async fn pending_approvals(&self) -> Result<Vec<PendingApproval>, SessionError> {
        self.policy.session_access()?;
        Ok(self
            .sessions
            .application_approvals(self.scope.clone())
            .await?
            .into_iter()
            .map(|approval| PendingApproval {
                scope: self.scope.clone(),
                approval,
                issued: Instant::now(),
                consumed: Arc::new(AtomicBool::new(false)),
            })
            .collect())
    }
    /// Apply the person's answer before delivering it to the guest waiter.
    /// If the subject requires grant review, send Always directly to the waiting
    /// host instead. Only that host can commit the grant after its policy check.
    pub async fn answer_approval(&self, offer: &PendingApproval, answer: PromptAnswer) -> Result<(), SessionError> {
        self.policy.session_access()?;
        if offer.scope != self.scope || offer.issued.elapsed() >= CALL_LIFETIME {
            return Err(SessionError::NotFound);
        }
        offer
            .consumed
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| SessionError::NotFound)?;
        self.sessions
            .application_answer(self.scope.clone(), offer.approval.clone(), answer)
            .await
    }
    /// Set the ceiling explicitly chosen by the actual embedding client.
    pub fn set_permission_mode(&self, mode: PermissionMode) -> Result<(), AdmissionError> {
        self.scope.authority.application(|app| {
            app.mode = mode;
            Ok(())
        })
    }
    /// Bind an existing root selected by the embedding application before guest load.
    pub async fn resume(&self, root: SessionId) -> Result<(), SessionError> {
        self.policy.session_access()?;
        self.scope
            .admit_root(root.clone())
            .map_err(|_| SessionError::NotFound)?;
        self.sessions.application_resume(self.scope.clone(), root).await
    }
    /// Apply a client-confirmed session rule against the canonical backend.
    pub async fn confirm_permission(
        &self,
        id: SessionId,
        event: trogonai_harness_permissions::session_state::ConfirmedRuleEvent,
    ) -> Result<(), SessionError> {
        self.policy.session_access()?;
        self.sessions
            .application_permission(self.scope.clone(), id, event)
            .await
    }
}

impl HostState {
    /// Retain the trusted client boundary while the component store is running.
    #[must_use]
    pub fn application_client(&self) -> ApplicationClient {
        ApplicationClient {
            policy: self.policy.clone(),
            sessions: self.stores.sessions.clone(),
            scope: self.store_scope.clone(),
        }
    }

    /// Set the permission ceiling chosen by the embedding client, before its next provider turn.
    pub fn set_application_permission_mode(&self, mode: PermissionMode) -> Result<(), AdmissionError> {
        self.store_scope.authority.application(|app| {
            app.mode = mode;
            Ok(())
        })
    }

    /// Open a trusted resume boundary before invoking guest load/open for this root.
    pub async fn resume_application_session(&self, root: SessionId) -> Result<(), SessionError> {
        self.policy.session_access()?;
        self.store_scope
            .admit_root(root.clone())
            .map_err(|_| SessionError::NotFound)?;
        self.stores
            .sessions
            .application_resume(self.store_scope.clone(), root)
            .await
    }

    /// Read canonical child approval offers for the actual embedding client.
    pub async fn pending_application_approvals(&self) -> Result<Vec<PendingApproval>, SessionError> {
        self.policy.session_access()?;
        Ok(self
            .stores
            .sessions
            .application_approvals(self.store_scope.clone())
            .await?
            .into_iter()
            .map(|approval| PendingApproval {
                scope: self.store_scope.clone(),
                approval,
                issued: Instant::now(),
                consumed: Arc::new(AtomicBool::new(false)),
            })
            .collect())
    }

    /// Commit the client's exact reviewed answer with the canonical locked scheduler.
    /// Call this before forwarding the response to the guest's permission waiter.
    /// For Always on a subject that requires grant review, forward the answer
    /// directly to the waiting host so it can check policy before committing.
    pub async fn answer_application_approval(
        &self,
        offer: &PendingApproval,
        answer: PromptAnswer,
    ) -> Result<(), SessionError> {
        self.policy.session_access()?;
        if offer.scope != self.store_scope || offer.issued.elapsed() >= CALL_LIFETIME {
            return Err(SessionError::NotFound);
        }
        offer
            .consumed
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| SessionError::NotFound)?;
        self.stores
            .sessions
            .application_answer(self.store_scope.clone(), offer.approval.clone(), answer)
            .await
    }

    /// Admit only the permission state produced by an actual client-confirmed rule command.
    pub async fn confirm_application_permission(
        &self,
        id: SessionId,
        event: trogonai_harness_permissions::session_state::ConfirmedRuleEvent,
    ) -> Result<(), SessionError> {
        self.policy.session_access()?;
        self.stores
            .sessions
            .application_permission(self.store_scope.clone(), id, event)
            .await
    }
}

#[cfg(test)]
mod tests;
