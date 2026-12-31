use std::future::Future;
use std::time::{SystemTime, UNIX_EPOCH};

use buffa_types::google::protobuf::Timestamp;
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogonai_secrets_credentials_proto::v1alpha1::TokenBundle;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef;

use super::{AdmittedStagedProbe, StagedProbeAccessError};
use crate::stage_custody::{StageStore, StagedLifecycle, staged_secret_ref_for_attempt};

/// The authoritative staged metadata needed for one identity-probe resolve.
#[derive(Clone, Debug, PartialEq)]
pub struct StagedProbeStage {
    pub staged_bundle_ref: SecretVersionRef,
    pub bundle: TokenBundle,
    pub expires_at: SystemTime,
}

/// Reads the current staged metadata for the admitted attempt.
///
/// `Ok(None)` means the stage is absent, closed, retired or expired. A read
/// failure is unavailable, never absence.
pub trait StagedProbeStageSource: Send + Sync {
    fn current(
        &self,
        admitted: &AdmittedStagedProbe,
        now: SystemTime,
    ) -> impl Future<Output = Result<Option<StagedProbeStage>, StagedProbeAccessError>> + Send;
}

/// Authoritative staged metadata over the protected credential history.
pub struct StageStoreStagedProbeStage<S> {
    store: StageStore<S>,
}

impl<S> StageStoreStagedProbeStage<S> {
    pub fn new(store: StageStore<S>) -> Self {
        Self { store }
    }
}

impl<S> StagedProbeStageSource for StageStoreStagedProbeStage<S>
where
    S: StreamRead<str> + StreamAppend<str>,
{
    async fn current(
        &self,
        admitted: &AdmittedStagedProbe,
        now: SystemTime,
    ) -> Result<Option<StagedProbeStage>, StagedProbeAccessError> {
        let attempt_id = admitted
            .attempt_ref
            .attempt_id
            .as_option()
            .ok_or(StagedProbeAccessError::Denied)?;
        let expected_ref = staged_secret_ref_for_attempt(attempt_id);
        if admitted.staged_bundle_ref.secret.as_option() != Some(&expected_ref)
            || admitted.staged_bundle_ref.version != super::STAGED_PROBE_STORE_VERSION
        {
            return Err(StagedProbeAccessError::Denied);
        }
        let snapshot = self
            .store
            .load_by_attempt(&admitted.attempt_ref)
            .await
            .map_err(|_| StagedProbeAccessError::Unavailable("staged credential history"))?;
        let Some(staged) = snapshot.present() else {
            return Ok(None);
        };
        if staged.attempt_ref != admitted.attempt_ref || staged.secret_ref != expected_ref {
            return Err(StagedProbeAccessError::Integrity);
        }
        if staged.lifecycle != StagedLifecycle::Staged {
            return Ok(None);
        }
        let current_ref = staged.current_version();
        if current_ref != admitted.staged_bundle_ref
            || staged.bundle.secret_version_ref.as_option() != Some(&current_ref)
        {
            return Ok(None);
        }
        let expires_at = system_time(&staged.expires_at)?;
        if expires_at <= now {
            return Ok(None);
        }
        Ok(Some(StagedProbeStage {
            staged_bundle_ref: current_ref,
            bundle: staged.bundle.clone(),
            expires_at,
        }))
    }
}

fn system_time(timestamp: &Timestamp) -> Result<SystemTime, StagedProbeAccessError> {
    let seconds = u64::try_from(timestamp.seconds).map_err(|_| StagedProbeAccessError::Integrity)?;
    let nanos = u32::try_from(timestamp.nanos).map_err(|_| StagedProbeAccessError::Integrity)?;
    if nanos >= 1_000_000_000 {
        return Err(StagedProbeAccessError::Integrity);
    }
    UNIX_EPOCH
        .checked_add(std::time::Duration::new(seconds, nanos))
        .ok_or(StagedProbeAccessError::Integrity)
}
