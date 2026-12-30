//! Carry the original supervisor from a broker-scheduled Ready append into a handoff.

use std::sync::{Weak, atomic::Ordering};

use super::{
    Arc, ExitAuthority, ManagedPlanSourceLease, PlanOwners, Registration, SessionAdmissionLease, SessionError,
    SessionFactCodec, SessionKey, StreamAppend, StreamPosition, StreamRead, SubjectPrincipal, SupervisedAttempt,
    SupervisorReady,
};
use crate::provider_connection::validation::session::{GrantError, ReadyLaunch};

/// Local evidence of a confirmed Ready append. The execution owner keeps
/// this handle in process. Retaining it must not keep a lost supervisor's
/// confirmation key alive.
pub struct HandoffReady {
    caller: SubjectPrincipal,
    registration: Weak<Registration>,
}

impl HandoffReady {
    pub(in crate::provider_connection) fn supervisor_for(
        &self,
        caller: &SubjectPrincipal,
        launch: &ReadyLaunch,
    ) -> Result<Arc<SupervisorReady>, GrantError> {
        let ready = self.registration.upgrade().ok_or(GrantError::Revoked)?;
        if &self.caller != caller || !ready.supervisor.matches_launch(launch) {
            return Err(GrantError::Denied);
        }
        if ready.retired.load(Ordering::Acquire) {
            return Err(GrantError::Revoked);
        }
        ready.lease.require_live().map_err(|_| GrantError::Revoked)?;
        Ok(ready.supervisor.clone())
    }
}

impl<S, O, C> SupervisedAttempt<S, O, C>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    O: PlanOwners<PlanLease: ManagedPlanSourceLease>,
    C: SessionFactCodec,
{
    /// Use instead of `mark_ready` for a fresh broker-scheduled handoff.
    /// A failed or ambiguous append produces no handle. Keep the original
    /// command and attempt for reconciliation. This never starts a turn.
    pub async fn mark_ready_for_handoff(
        &self,
        original: &[u8],
    ) -> Result<(StreamPosition, HandoffReady), SessionError> {
        if !matches!(self.exit_authority, ExitAuthority::Broker) {
            return Err(SessionError::SourceChanged);
        }
        let ready = self.ready.get().ok_or(SessionError::SourceChanged)?;
        let position = self.mark_ready(original).await?;
        Ok((
            position,
            HandoffReady {
                caller: self.launch.caller.clone(),
                registration: Arc::downgrade(ready),
            },
        ))
    }
}
