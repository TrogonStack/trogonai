//! Host-only admission for canonical scheduler authority changes.
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};
use trogonai_harness_contracts::permission::SessionGrant;
use trogonai_harness_subagent::{child_state::Child, configuration::Configuration, create_store::Entry};
use trogonai_harness_types::SessionId;

mod constants;
use constants::MAX_ADMISSIONS;

/// Refusal of a host admission. No guest import can issue these permits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdmissionError {
    /// This embedding already belongs to another root or has no admitted root.
    #[error("session authority does not match")]
    RootMismatch,
    /// Outstanding host admissions have reached their bound.
    #[error("session admission capacity exceeded")]
    Capacity,
    /// The authority mutex is unavailable.
    #[error("session authority unavailable")]
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChildAdmission {
    pub parent: SessionId,
    pub entry: Entry,
    pub configuration: Configuration,
}
#[derive(Debug, Default)]
struct Admitted {
    root: Option<SessionId>,
    application: crate::application_authority::ApplicationAuthority,
    children: HashMap<SessionId, ChildAdmission>,
    controls: HashMap<SessionId, Configuration>,
    managed: HashMap<SessionId, Child>,
    issued_managed: HashMap<SessionId, u64>,
    grants: Vec<SessionGrant>,
    approvals:
        HashMap<trogonai_harness_subagent::name::OperationId, trogonai_harness_subagent::communication::Approval>,
    permissions: HashMap<SessionId, trogonai_harness_permissions::session_state::SessionPermissions>,
}
#[derive(Debug, Clone, Default)]
pub(crate) struct ScopeAuthority(Arc<Mutex<Admitted>>);
impl PartialEq for ScopeAuthority {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for ScopeAuthority {}
impl Hash for ScopeAuthority {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}
impl ScopeAuthority {
    pub(crate) fn application<R>(
        &self,
        f: impl FnOnce(&mut crate::application_authority::ApplicationAuthority) -> Result<R, AdmissionError>,
    ) -> Result<R, AdmissionError> {
        let mut state = self.0.lock().map_err(|_| AdmissionError::Unavailable)?;
        f(&mut state.application)
    }
    pub fn bind(&self, root: SessionId) -> Result<(), AdmissionError> {
        let mut state = self.0.lock().map_err(|_| AdmissionError::Unavailable)?;
        if state.root.as_ref().is_some_and(|id| id != &root) {
            return Err(AdmissionError::RootMismatch);
        }
        state.root = Some(root);
        Ok(())
    }
    pub fn root(&self) -> Option<SessionId> {
        self.0.lock().ok()?.root.clone()
    }
    pub fn child(&self, id: &SessionId) -> Option<ChildAdmission> {
        self.0.lock().ok()?.children.get(id).cloned()
    }
    pub fn managed(&self, id: &SessionId) -> Option<Child> {
        self.0.lock().ok()?.managed.get(id).cloned()
    }
    pub fn control(&self, id: &SessionId) -> Option<Configuration> {
        self.0.lock().ok()?.controls.get(id).cloned()
    }
    pub fn grants(&self) -> Vec<SessionGrant> {
        self.0.lock().map(|s| s.grants.clone()).unwrap_or_default()
    }
    pub fn managed_was_issued(&self, child: &Child) -> bool {
        self.0
            .lock()
            .map(|state| {
                state
                    .issued_managed
                    .get(&child.id)
                    .is_some_and(|generation| *generation >= child.work_generation)
            })
            .unwrap_or(true)
    }
    pub fn configuration_committed(&self, id: &SessionId) {
        if let Ok(mut state) = self.0.lock() {
            state.controls.remove(id);
            state.children.remove(id);
        }
    }
    pub fn scheduler_committed(
        &self,
        reservations: &trogonai_harness_subagent::create_store::Record,
        registry: &trogonai_harness_subagent::child_state::Registry,
    ) {
        if let Ok(mut state) = self.0.lock() {
            if state.root.as_ref() != Some(&reservations.root_id) || registry.parent_id != reservations.root_id {
                return;
            }
            state.children.retain(|_, admission| {
                reservations.has_outstanding(&admission.entry.operation_id)
                    || reservations.entries.contains(&admission.entry)
            });
            state.application.scheduler_committed(reservations, registry);
            state.managed.retain(|id, admission| {
                admission.active.as_ref().is_some_and(|active| {
                    reservations
                        .outstanding_operations
                        .iter()
                        .any(|operation| operation.as_str() == active.id)
                }) || registry.children.iter().any(|child| {
                    &child.id == id
                        && child.active.is_some()
                        && child.active == admission.active
                        && child.work_generation == admission.work_generation
                        && child.kind == admission.kind
                })
            });
            let pending: Vec<_> = state.managed.keys().cloned().collect();
            state
                .issued_managed
                .retain(|id, _| registry.children.iter().any(|child| &child.id == id) || pending.contains(id));
        }
    }
    pub fn permissions_committed(&self, id: &SessionId) {
        if let Ok(mut state) = self.0.lock() {
            state.permissions.remove(id);
        }
    }
    pub fn approval_committed(&self, id: &trogonai_harness_subagent::name::OperationId) {
        if let Ok(mut state) = self.0.lock() {
            state.approvals.remove(id);
        }
    }
    pub fn managed_committed(&self, child: &Child) {
        if let Ok(mut state) = self.0.lock()
            && (state.issued_managed.len() < MAX_ADMISSIONS || state.issued_managed.contains_key(&child.id))
        {
            let generation = state.issued_managed.entry(child.id.clone()).or_default();
            *generation = (*generation).max(child.work_generation);
        }
    }
    pub fn admit_child(
        &self,
        parent: SessionId,
        entry: Entry,
        configuration: Configuration,
    ) -> Result<(), AdmissionError> {
        let mut state = self.0.lock().map_err(|_| AdmissionError::Unavailable)?;
        if state.root.is_none() {
            return Err(AdmissionError::RootMismatch);
        }
        if state.children.len() >= MAX_ADMISSIONS && !state.children.contains_key(&entry.child_id) {
            return Err(AdmissionError::Capacity);
        }
        let admission = ChildAdmission {
            parent,
            entry,
            configuration,
        };
        if let Some(held) = state.children.get(&admission.entry.child_id) {
            if held != &admission {
                return Err(AdmissionError::RootMismatch);
            }
            return Ok(());
        }
        state.children.insert(admission.entry.child_id.clone(), admission);
        Ok(())
    }
    pub fn admit_control(&self, id: SessionId, configuration: Configuration) -> Result<(), AdmissionError> {
        let mut state = self.0.lock().map_err(|_| AdmissionError::Unavailable)?;
        if state.root.is_none() {
            return Err(AdmissionError::RootMismatch);
        }
        if state.controls.len() >= MAX_ADMISSIONS && !state.controls.contains_key(&id) {
            return Err(AdmissionError::Capacity);
        }
        state.controls.insert(id, configuration);
        Ok(())
    }
    pub fn admit_managed(&self, child: Child) -> Result<(), AdmissionError> {
        let mut state = self.0.lock().map_err(|_| AdmissionError::Unavailable)?;
        if state.root.is_none() {
            return Err(AdmissionError::RootMismatch);
        }
        if state.issued_managed.len() >= MAX_ADMISSIONS && !state.issued_managed.contains_key(&child.id) {
            return Err(AdmissionError::Capacity);
        }
        if state.managed.len() >= MAX_ADMISSIONS && !state.managed.contains_key(&child.id) {
            return Err(AdmissionError::Capacity);
        }
        state.managed.insert(child.id.clone(), child);
        Ok(())
    }
    pub fn approval(
        &self,
        id: &trogonai_harness_subagent::name::OperationId,
    ) -> Option<trogonai_harness_subagent::communication::Approval> {
        self.0.lock().ok()?.approvals.get(id).cloned()
    }
    pub fn permissions(
        &self,
        id: &SessionId,
    ) -> Option<trogonai_harness_permissions::session_state::SessionPermissions> {
        self.0.lock().ok()?.permissions.get(id).cloned()
    }
    pub fn admit_approval(
        &self,
        approval: trogonai_harness_subagent::communication::Approval,
    ) -> Result<(), AdmissionError> {
        let mut state = self.0.lock().map_err(|_| AdmissionError::Unavailable)?;
        if state.root.as_ref() != Some(&approval.root_id) {
            return Err(AdmissionError::RootMismatch);
        }
        let key = approval.id.clone();
        if state.approvals.len() >= MAX_ADMISSIONS && !state.approvals.contains_key(&key) {
            return Err(AdmissionError::Capacity);
        }
        state.approvals.insert(key, approval);
        Ok(())
    }
    pub fn admit_permissions(
        &self,
        id: SessionId,
        permissions: trogonai_harness_permissions::session_state::SessionPermissions,
    ) -> Result<(), AdmissionError> {
        let mut state = self.0.lock().map_err(|_| AdmissionError::Unavailable)?;
        if state.root.is_none() {
            return Err(AdmissionError::RootMismatch);
        }
        if state.permissions.len() >= MAX_ADMISSIONS && !state.permissions.contains_key(&id) {
            return Err(AdmissionError::Capacity);
        }
        state.permissions.insert(id, permissions);
        Ok(())
    }
    pub fn admit_grants(&self, grants: &[SessionGrant]) -> Result<(), AdmissionError> {
        let mut state = self.0.lock().map_err(|_| AdmissionError::Unavailable)?;
        if state.root.is_none() {
            return Err(AdmissionError::RootMismatch);
        }
        let mut next = state.grants.clone();
        for grant in grants {
            if !next.contains(grant) {
                next.push(grant.clone());
            }
        }
        if next.len() > MAX_ADMISSIONS {
            return Err(AdmissionError::Capacity);
        }
        state.grants = next;
        Ok(())
    }
}
