//! Attach a replacement execution owner to existing Session storage.
//! The deployment supplies the trusted tenant, Session key, executor
//! principal, plan owners and sealing codec. This handle never mints
//! approvals, permissions or request pins.

use std::sync::Arc;

use async_nats::jetstream;
use trogon_decider_runtime::{StreamAppend, StreamPosition, StreamRead};
use trogon_identity_types::SubjectPrincipal;
use trogon_session_plan::{ManagedPlanAdmission, ManagedPlanSourceLease, PlanError, PlanOwners, RegisteredPlanDecoder};
use trogon_session_store::{
    SessionError, SessionFactCodec, SessionKey, SessionNativeError, SessionRuntime, SessionStreamProfile,
};

use super::super::{ApprovedRecoveredExit, ApprovedStartCommand, TenantAccount};
use super::SupervisedAttempt;

/// Trusted tenant, Session and executor principal for one execution owner.
#[derive(Clone)]
pub struct SupervisedSessionScope {
    pub tenant: TenantAccount,
    pub key: SessionKey,
    pub caller: SubjectPrincipal,
}

/// Trusted execution owner for one Session. Opens existing storage and issues
/// attempts only for the exact tenant, key and authenticated principal.
pub struct SupervisedSession<S, O, C> {
    scope: SupervisedSessionScope,
    store: Arc<S>,
    owners: Arc<O>,
    codec: Arc<C>,
}

impl<S, O, C> Clone for SupervisedSession<S, O, C> {
    fn clone(&self) -> Self {
        Self {
            scope: self.scope.clone(),
            store: self.store.clone(),
            owners: self.owners.clone(),
            codec: self.codec.clone(),
        }
    }
}

impl SupervisedSessionScope {
    /// Attach to pre-provisioned Session storage for this exact scope.
    /// A missing or incompatible stream stops startup.
    pub async fn open<O, C>(
        self,
        profile: &SessionStreamProfile,
        js: jetstream::Context,
        snapshots: &str,
        owners: Arc<O>,
        codec: Arc<C>,
    ) -> Result<
        SupervisedSession<impl StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static + use<O, C>, O, C>,
        SessionNativeError,
    > {
        if self.key.namespace() != profile.namespace() {
            return Err(SessionNativeError::InvalidProfile);
        }
        Ok(SupervisedSession {
            scope: self,
            store: Arc::new(profile.open_writer(js, snapshots).await?),
            owners,
            codec,
        })
    }
}

impl<S, O, C> SupervisedSession<S, O, C> {
    fn matches_start(&self, approval: &ApprovedStartCommand) -> bool {
        let pins = &approval.pins;
        pins.tenant == self.scope.tenant && pins.key == self.scope.key && pins.caller == self.scope.caller
    }
}

impl<S, O, C> SupervisedSession<S, O, C>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    O: PlanOwners<PlanLease: ManagedPlanSourceLease>,
    C: SessionFactCodec,
{
    pub(in crate::provider_connection) fn turn_reader(
        &self,
        tenant: &TenantAccount,
        key: &SessionKey,
    ) -> Result<Arc<SessionRuntime<S, ManagedPlanAdmission<O>, C>>, PlanError> {
        if tenant != &self.scope.tenant || key != &self.scope.key {
            return Err(PlanError::OriginalSourceMismatch);
        }
        self.turn_runtime(self.owners.clone())
    }

    pub(in super::super) fn turn_owners(&self) -> Arc<O> {
        self.owners.clone()
    }

    pub(in super::super) fn turn_runtime<P: PlanOwners<PlanLease: ManagedPlanSourceLease>>(
        &self,
        owners: Arc<P>,
    ) -> Result<Arc<SessionRuntime<S, ManagedPlanAdmission<P>, C>>, PlanError> {
        let admission = ManagedPlanAdmission::new(RegisteredPlanDecoder::managed_primary_contract(), owners)?;
        Ok(Arc::new(SessionRuntime::new(
            self.store.clone(),
            Arc::new(admission),
            self.codec.clone(),
        )))
    }

    /// Issue an attempt only when the scheduler's pins match this owner's scope.
    pub fn bind_attempt(&self, approval: ApprovedStartCommand) -> Result<SupervisedAttempt<S, O, C>, PlanError> {
        if !self.matches_start(&approval) {
            return Err(PlanError::OriginalSourceMismatch);
        }
        SupervisedAttempt::from_approval(
            self.store.clone(),
            self.owners.clone(),
            self.codec.clone(),
            &self.scope.tenant,
            approval,
        )
    }

    /// Retire an abandoned attempt after the exit observer confirms termination.
    /// The owner's tenant, Session key and principal must match the approval.
    pub async fn retire_after_loss(&self, approval: &ApprovedRecoveredExit) -> Result<StreamPosition, SessionError> {
        SupervisedAttempt::retire_after_loss(
            self.store.clone(),
            self.owners.clone(),
            self.codec.clone(),
            &self.scope.tenant,
            &self.scope.caller,
            &self.scope.key,
            approval,
        )
        .await
    }
}
