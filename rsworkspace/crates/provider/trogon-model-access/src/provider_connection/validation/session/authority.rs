//! In-process authorization for one authenticated launch and one approved
//! principal. The deployment owns both validity publishers and the pins.
//! Neither approval may be constructed from a caller's proposed plan or Ready object.

mod inventory;
pub use inventory::{
    APPROVAL_STREAM, ApprovalPermissions, ApprovalPermissionsError, ApprovalRole, AttemptApprovals, EndCommandPins,
    PrimaryAccessPins, RecoveredExitPins, RegistryAssignmentPins, SourceAccessPins, StartCommandPins, TurnAccessPins,
    approval_stream_config, approval_subjects,
};

use std::time::Instant;

use tokio::sync::watch;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_plan::{ManagedTurnPins, wire::plan::ModelDriverRef};
use trogon_session_store::SessionAdmissionLease;

use super::{
    GrantError, PrimaryGrantAuthority, ReadyLaunch, ReadyLaunchAuthority, SessionKey, SessionRouteError, TenantAccount,
    VerifiedReadyRoute,
};

/// One revision of a deployment approval. Changing or dropping the publisher
/// permanently invalidates outstanding leases, including on rapid reapproval.
#[derive(Clone)]
pub struct ApprovalLease {
    live: watch::Receiver<bool>,
    deadline: Instant,
}

impl ApprovalLease {
    pub(super) fn retain(live: watch::Receiver<bool>, deadline: Instant) -> Self {
        Self { live, deadline }
    }

    pub(crate) fn acquire(signal: &watch::Receiver<bool>, deadline: Instant) -> Self {
        let mut live = signal.clone();
        live.mark_unchanged();
        Self { live, deadline }
    }
}

impl SessionAdmissionLease for ApprovalLease {
    type Error = std::io::Error;

    fn require_live(&self) -> Result<(), Self::Error> {
        if Instant::now() >= self.deadline || !*self.live.borrow() || self.live.has_changed().unwrap_or(true) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    fn deadline(&self) -> Instant {
        self.deadline
    }

    async fn withdrawn(&self) {
        if self.require_live().is_ok() {
            let mut live = self.live.clone();
            tokio::select! {
                _ = live.changed() => {},
                () = tokio::time::sleep_until(self.deadline.into()) => {},
            }
        }
    }
}

/// The execution inventory supplies the measurements and per-attempt keys.
/// Keep the sender in the launch owner. Publish false before replacing a launch.
#[derive(Clone)]
pub struct ApprovedLaunch {
    pub launch: ReadyLaunch,
    pub live: watch::Receiver<bool>,
    pub deadline: Instant,
}

impl ReadyLaunchAuthority for ApprovedLaunch {
    type Lease = ApprovalLease;

    async fn authorize(
        &self,
        tenant: &TenantAccount,
        key: &SessionKey,
        attempt: &str,
    ) -> Result<Option<(ReadyLaunch, ApprovalLease)>, SessionRouteError> {
        if tenant != &self.launch.tenant || key != &self.launch.key || attempt != self.launch.attempt {
            return Ok(None);
        }
        let lease = ApprovalLease::acquire(&self.live, self.deadline);
        lease.require_live().map_err(|_| SessionRouteError::Attestation)?;
        Ok(Some((self.launch.clone(), lease)))
    }
}

/// The model owner independently approves the exact plan, driver release and
/// reader for an attempt. Use a distinct publisher from the execution owner.
#[derive(Clone)]
pub struct ApprovedPrimaryAccess {
    pub tenant: TenantAccount,
    pub key: SessionKey,
    pub attempt: String,
    pub reader: SubjectPrincipal,
    pub audience: NatsToken,
    pub plan_digest: [u8; 32],
    pub model: String,
    pub driver: ModelDriverRef,
    pub live: watch::Receiver<bool>,
    pub deadline: Instant,
}

/// The source owner independently approves one exact caller and plan digest
/// for a Session. Recovery spans attempt boundaries, so pins omit attempt.
pub(super) struct ApprovedSourceAccess {
    pins: SourceAccessPins,
    lease: ApprovalLease,
}

impl ApprovedSourceAccess {
    pub(super) fn from_watch(pins: SourceAccessPins, live: watch::Receiver<bool>, deadline: Instant) -> Self {
        Self {
            pins,
            lease: ApprovalLease::retain(live, deadline),
        }
    }

    /// Consume this decision for one matching tenant, Session and plan digest.
    /// Returns the approved caller with the original retained lease only while
    /// the inventory decision remains live.
    pub(super) fn into_authorized(
        self,
        tenant: &TenantAccount,
        key: &SessionKey,
        plan_digest: &[u8; 32],
    ) -> Result<(SubjectPrincipal, ApprovalLease), GrantError> {
        self.require_authorized(tenant, key, plan_digest)?;
        Ok((self.pins.caller, self.lease))
    }

    /// Borrow the retained watch so the caller can check the entire group
    /// before releasing any of its source decisions.
    fn require_authorized(
        &self,
        tenant: &TenantAccount,
        key: &SessionKey,
        plan_digest: &[u8; 32],
    ) -> Result<(), GrantError> {
        if &self.pins.tenant != tenant || &self.pins.key != key || &self.pins.plan_digest != plan_digest {
            return Err(GrantError::Denied);
        }
        if Instant::now() >= SessionAdmissionLease::deadline(&self.lease) {
            return Err(GrantError::Expired);
        }
        self.lease.require_live().map_err(|_| GrantError::Revoked)
    }
}

/// The turn owner independently approves one exact managed turn. Keep this
/// publisher distinct from launch, primary and source roles.
pub struct ApprovedTurn {
    pins: TurnAccessPins,
    lease: ApprovalLease,
}

impl ApprovedTurn {
    pub(super) fn from_watch(pins: TurnAccessPins, live: watch::Receiver<bool>, deadline: Instant) -> Self {
        Self {
            pins,
            lease: ApprovalLease::retain(live, deadline),
        }
    }

    /// Wait for this exact decision to expire or be withdrawn.
    pub async fn withdrawn(&self) {
        self.lease.withdrawn().await
    }

    /// Consume this decision for one matching tenant and ManagedTurnPins.
    /// Returns the original retained lease only while the inventory decision
    /// remains live. The decision itself cannot be forged from proposed pins.
    pub(super) fn into_authorized(
        self,
        tenant: &TenantAccount,
        pins: &ManagedTurnPins,
    ) -> Result<ApprovalLease, GrantError> {
        if &self.pins.tenant != tenant || &self.pins.pins != pins {
            return Err(GrantError::Denied);
        }
        if Instant::now() >= SessionAdmissionLease::deadline(&self.lease) {
            return Err(GrantError::Expired);
        }
        self.lease.require_live().map_err(|_| GrantError::Revoked)?;
        Ok(self.lease)
    }
}

/// The scheduler independently approves one exact StartExecutionAttempt.
/// Keep this publisher distinct from launch, primary and exit-observer roles.
#[derive(Clone)]
pub struct ApprovedStartCommand {
    pub(super) pins: StartCommandPins,
    pub(super) live: watch::Receiver<bool>,
    pub(super) deadline: Instant,
}

/// The exit observer independently approves one exact EndExecutionAttempt.
/// Keep this publisher distinct from launch, primary and scheduler roles.
#[derive(Clone)]
pub struct ApprovedEndCommand {
    pub(super) pins: EndCommandPins,
    pub(super) live: watch::Receiver<bool>,
    pub(super) deadline: Instant,
}

/// Exit-observer approval for retirement after supervisor loss. Shares the
/// same decision slot as ordinary exit with a distinct digest.
#[derive(Clone)]
pub struct ApprovedRecoveredExit {
    pub(super) pins: RecoveredExitPins,
    pub(super) live: watch::Receiver<bool>,
    pub(super) deadline: Instant,
}

impl PrimaryGrantAuthority for ApprovedPrimaryAccess {
    type Lease = ApprovalLease;

    fn audience(&self) -> &NatsToken {
        &self.audience
    }

    async fn authorize(
        &self,
        reader: &SubjectPrincipal,
        route: &VerifiedReadyRoute,
    ) -> Result<Option<ApprovalLease>, GrantError> {
        let launch = route.launch();
        let identity = route.identity();
        let primary = &identity.primary().route;
        if reader != &self.reader
            || self.tenant != launch.tenant
            || self.key != launch.key
            || self.attempt != launch.attempt
            || &self.plan_digest != identity.plan_digest()
            || self.model != primary.provider_model.value
            || primary.driver.as_option() != Some(&self.driver)
        {
            return Ok(None);
        }
        if Instant::now() >= self.deadline {
            return Err(GrantError::Expired);
        }
        let lease = ApprovalLease::acquire(&self.live, self.deadline);
        lease.require_live().map_err(|_| GrantError::Revoked)?;
        Ok(Some(lease))
    }
}

#[cfg(any(test, feature = "trusted-acp-peer"))]
impl<E> super::SessionRoutes<E, ApprovedLaunch> {
    /// Pin both approval generations across Ready verification, inventory
    /// lookup and installation. A replacement cannot inherit a pending review.
    pub(in crate::provider_connection) fn review_lease(
        &self,
        access: &ApprovedPrimaryAccess,
    ) -> Result<trogon_session_plan::CombinedLease<ApprovalLease, ApprovalLease>, SessionRouteError> {
        let launch = &self.launches;
        if access.tenant != launch.launch.tenant
            || access.key != launch.launch.key
            || access.attempt != launch.launch.attempt
            || launch.live.same_channel(&access.live)
        {
            return Err(SessionRouteError::Attestation);
        }
        let lease = trogon_session_plan::CombinedLease::new(
            ApprovalLease::acquire(&launch.live, launch.deadline),
            ApprovalLease::acquire(&access.live, access.deadline),
        );
        lease.require_live().map_err(|_| SessionRouteError::Attestation)?;
        Ok(lease)
    }
}

#[cfg(test)]
mod tests;
