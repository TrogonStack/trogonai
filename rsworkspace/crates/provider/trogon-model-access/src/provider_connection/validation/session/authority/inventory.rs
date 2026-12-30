//! Separate execution, model, source, turn, scheduler and exit-observer owners
//! publish approval digests under disjoint broker grants. The reader supplies
//! independently authenticated inventory. No Ready object, Team binding or
//! caller can supply these pins.

mod constants;
mod history;
mod permissions;
mod pins;
mod plan_sources;
mod registry_plan;
mod stream;
#[cfg(test)]
mod tests;
mod worker;
pub use worker::RegistryAssignmentPins;

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use async_nats::jetstream::Context;
use sha2::{Digest as _, Sha256};
use tokio::sync::watch;
use tokio::time::{sleep, sleep_until, timeout};

use super::{
    ApprovedEndCommand, ApprovedLaunch, ApprovedPrimaryAccess, ApprovedRecoveredExit, ApprovedSourceAccess,
    ApprovedStartCommand, ApprovedTurn, GrantError, ReadyLaunch, SessionKey, TenantAccount,
};
#[cfg(test)]
use super::{ModelDriverRef, NatsToken, SubjectPrincipal};
pub use constants::APPROVAL_STREAM;
use constants::{APPROVAL_FILTER_SUFFIX, READ_TIMEOUT, REFRESH_INTERVAL};
use history::History;
pub use permissions::{ApprovalPermissions, ApprovalPermissionsError, ApprovalRole};
pub use pins::{
    EndCommandPins, PrimaryAccessPins, RecoveredExitPins, SourceAccessPins, StartCommandPins, TurnAccessPins,
};
pub use stream::approval_stream_config;

/// Configure one literal filter per broker account in the protected stream.
pub fn approval_subjects(tenant: &TenantAccount) -> String {
    format!("{tenant}{APPROVAL_FILTER_SUFFIX}")
}

/// Open a separate handle under each owner's credentials. Only the execution
/// owner may publish launch rows, only the model owner may publish primary
/// rows, only the source owner may publish source rows, and only the turn
/// owner may publish turn rows. The Session host needs read access only.
#[derive(Clone)]
pub struct AttemptApprovals {
    tenant: TenantAccount,
    history: History,
}

struct Approval {
    subject: String,
    digest: [u8; 32],
}

fn deadline(expires_at_ms: u64) -> Result<Instant, GrantError> {
    let start = Instant::now();
    let expires = UNIX_EPOCH
        .checked_add(std::time::Duration::from_millis(expires_at_ms))
        .ok_or(GrantError::Denied)?;
    let left = expires
        .duration_since(SystemTime::now())
        .map_err(|_| GrantError::Expired)?;
    start.checked_add(left).ok_or(GrantError::Denied)
}

impl AttemptApprovals {
    /// Bind to an existing protected history. Never provision during admission.
    pub async fn open(js: &Context, tenant: TenantAccount) -> Result<Self, GrantError> {
        let history = History::open(js, &tenant).await?;
        Ok(Self { tenant, history })
    }

    fn subject(
        &self,
        tenant: &TenantAccount,
        key: &SessionKey,
        attempt: &str,
        role: &str,
    ) -> Result<String, GrantError> {
        if tenant != &self.tenant || attempt.is_empty() {
            return Err(GrantError::Denied);
        }
        let mut hash = Sha256::new();
        hash.update(key.subject().as_bytes());
        hash.update([0]);
        hash.update(attempt.as_bytes());
        Ok(format!(
            "{tenant}.model-access.approvals.{role}.{}",
            hex::encode(hash.finalize())
        ))
    }

    fn launch(&self, pins: &ReadyLaunch) -> Result<Approval, GrantError> {
        Ok(Approval {
            subject: self.subject(&pins.tenant, &pins.key, &pins.attempt, "launch")?,
            digest: pins::launch_digest(pins)?,
        })
    }

    fn primary(&self, pins: &PrimaryAccessPins) -> Result<Approval, GrantError> {
        Ok(Approval {
            subject: self.subject(&pins.tenant, &pins.key, &pins.attempt, "primary")?,
            digest: pins::primary_digest(pins)?,
        })
    }

    fn source(&self, pins: &SourceAccessPins) -> Result<Approval, GrantError> {
        Ok(Approval {
            subject: self.subject(
                &pins.tenant,
                &pins.key,
                pins.grant_id.as_str(),
                ApprovalRole::Source.as_str(),
            )?,
            digest: pins::source_digest(pins)?,
        })
    }

    fn turn(&self, pins: &TurnAccessPins) -> Result<Approval, GrantError> {
        Ok(Approval {
            subject: self.subject(
                &pins.tenant,
                pins.pins.key(),
                pins.pins.turn_id(),
                ApprovalRole::Turn.as_str(),
            )?,
            digest: pins::turn_digest(pins)?,
        })
    }

    fn start(&self, pins: &StartCommandPins) -> Result<Approval, GrantError> {
        Ok(Approval {
            subject: self.subject(&pins.tenant, &pins.key, &pins.attempt, ApprovalRole::Scheduler.as_str())?,
            digest: pins::start_command_digest(pins)?,
        })
    }

    // Ordinary and recovered exits compete for the same one-use decision.
    fn exit_subject(&self, pins: &EndCommandPins) -> Result<String, GrantError> {
        self.subject(
            &pins.tenant,
            &pins.key,
            &pins.attempt,
            ApprovalRole::ExitObserver.as_str(),
        )
    }

    fn end(&self, pins: &EndCommandPins) -> Result<Approval, GrantError> {
        Ok(Approval {
            subject: self.exit_subject(pins)?,
            digest: pins::end_command_digest(pins)?,
        })
    }

    fn recovered_exit(&self, pins: &RecoveredExitPins) -> Result<Approval, GrantError> {
        Ok(Approval {
            subject: self.exit_subject(&pins.end)?,
            digest: pins::recovered_exit_digest(pins)?,
        })
    }

    /// Execution owner only. Supply an absolute Unix millisecond expiry.
    pub async fn approve_launch(&self, pins: &ReadyLaunch, expires_at_ms: u64) -> Result<u64, GrantError> {
        self.approve(self.launch(pins)?, expires_at_ms).await
    }

    /// Model owner only. Supply an absolute Unix millisecond expiry.
    pub async fn approve_primary(&self, pins: &PrimaryAccessPins, expires_at_ms: u64) -> Result<u64, GrantError> {
        self.approve(self.primary(pins)?, expires_at_ms).await
    }

    /// Source owner only. Supply an absolute Unix millisecond expiry.
    pub async fn approve_source(&self, pins: &SourceAccessPins, expires_at_ms: u64) -> Result<u64, GrantError> {
        self.approve(self.source(pins)?, expires_at_ms).await
    }

    /// Turn owner only. Supply an absolute Unix millisecond expiry.
    pub async fn approve_turn(&self, pins: &TurnAccessPins, expires_at_ms: u64) -> Result<u64, GrantError> {
        self.approve(self.turn(pins)?, expires_at_ms).await
    }

    /// Scheduler only. Supply an absolute Unix millisecond expiry.
    pub async fn approve_start(&self, pins: &StartCommandPins, expires_at_ms: u64) -> Result<u64, GrantError> {
        self.approve(self.start(pins)?, expires_at_ms).await
    }

    /// Exit observer only. Supply an absolute Unix millisecond expiry.
    pub async fn approve_end(&self, pins: &EndCommandPins, expires_at_ms: u64) -> Result<u64, GrantError> {
        self.approve(self.end(pins)?, expires_at_ms).await
    }

    /// Exit observer only after supervisor loss. Shares the end subject.
    pub async fn approve_recovered_exit(
        &self,
        pins: &RecoveredExitPins,
        expires_at_ms: u64,
    ) -> Result<u64, GrantError> {
        self.approve(self.recovered_exit(pins)?, expires_at_ms).await
    }

    async fn approve(&self, approval: Approval, expires_at_ms: u64) -> Result<u64, GrantError> {
        deadline(expires_at_ms)?;
        let result = self
            .history
            .grant(&approval.subject, &approval.digest, expires_at_ms)
            .await;
        if matches!(result, Err(GrantError::Replay | GrantError::ClaimUnconfirmed)) {
            // A lost acknowledgment must not leave the issuer unable to revoke.
            // Never extend a grant or accept another generation on retry.
            let (revision, expiry) = self.history.current(&approval.subject, &approval.digest).await?;
            if expiry == expires_at_ms {
                return Ok(revision);
            }
            return Err(GrantError::Replay);
        }
        result
    }

    /// Withdraw only the matching launch. Reapproval needs a new attempt.
    pub async fn revoke_launch(&self, pins: &ReadyLaunch, revision: u64) -> Result<(), GrantError> {
        self.revoke(self.launch(pins)?, revision).await
    }

    /// Withdraw only the matching model authorization.
    pub async fn revoke_primary(&self, pins: &PrimaryAccessPins, revision: u64) -> Result<(), GrantError> {
        self.revoke(self.primary(pins)?, revision).await
    }

    /// Withdraw only the matching session-source authorization.
    pub async fn revoke_source(&self, pins: &SourceAccessPins, revision: u64) -> Result<(), GrantError> {
        self.revoke(self.source(pins)?, revision).await
    }

    /// Withdraw only the matching managed-turn authorization.
    pub async fn revoke_turn(&self, pins: &TurnAccessPins, revision: u64) -> Result<(), GrantError> {
        self.revoke(self.turn(pins)?, revision).await
    }

    /// Withdraw only the matching start command. Reapproval needs a new attempt.
    pub async fn revoke_start(&self, pins: &StartCommandPins, revision: u64) -> Result<(), GrantError> {
        self.revoke(self.start(pins)?, revision).await
    }

    /// Withdraw only the matching end command. Reapproval needs a new attempt.
    pub async fn revoke_end(&self, pins: &EndCommandPins, revision: u64) -> Result<(), GrantError> {
        self.revoke(self.end(pins)?, revision).await
    }

    /// Withdraw only the matching recovered exit. Reapproval needs a new attempt.
    pub async fn revoke_recovered_exit(&self, pins: &RecoveredExitPins, revision: u64) -> Result<(), GrantError> {
        self.revoke(self.recovered_exit(pins)?, revision).await
    }

    async fn revoke(&self, approval: Approval, revision: u64) -> Result<(), GrantError> {
        let (current, _) = self.history.current(&approval.subject, &approval.digest).await?;
        if current != revision {
            return Err(GrantError::Denied);
        }
        self.history.revoke(&approval.subject, revision).await
    }

    /// Resolve the execution owner's exact measurements and monitor withdrawal.
    pub async fn watch_launch(&self, launch: ReadyLaunch) -> Result<ApprovedLaunch, GrantError> {
        let (live, deadline) = self.watch(self.launch(&launch)?).await?;
        Ok(ApprovedLaunch { launch, live, deadline })
    }

    /// Resolve the exact reader, driver and plan independently of the launch.
    pub async fn watch_primary(&self, pins: PrimaryAccessPins) -> Result<ApprovedPrimaryAccess, GrantError> {
        let (live, deadline) = self.watch(self.primary(&pins)?).await?;
        Ok(ApprovedPrimaryAccess {
            tenant: pins.tenant,
            key: pins.key,
            attempt: pins.attempt,
            reader: pins.reader,
            audience: pins.audience,
            plan_digest: pins.plan_digest,
            model: pins.model,
            driver: pins.driver,
            live,
            deadline,
        })
    }

    /// Resolve the exact caller and plan for one session-source grant.
    pub(in super::super) async fn watch_source(
        &self,
        pins: SourceAccessPins,
    ) -> Result<ApprovedSourceAccess, GrantError> {
        let (live, deadline) = self.watch(self.source(&pins)?).await?;
        Ok(ApprovedSourceAccess::from_watch(pins, live, deadline))
    }

    /// Resolve the exact managed-turn pins and monitor withdrawal.
    pub async fn watch_turn(&self, pins: TurnAccessPins) -> Result<ApprovedTurn, GrantError> {
        let (live, deadline) = self.watch(self.turn(&pins)?).await?;
        Ok(ApprovedTurn::from_watch(pins, live, deadline))
    }

    /// A reserved Team handoff can arrive before its independent approval.
    /// Wait only for an empty subject. Once any row exists, authenticate it
    /// exactly once, including irreversible withdrawals and mismatched pins.
    #[cfg(any(test, feature = "team-sessions"))]
    pub(in crate::provider_connection) async fn wait_for_turn(
        &self,
        pins: TurnAccessPins,
    ) -> Result<ApprovedTurn, GrantError> {
        let approval = self.turn(&pins)?;
        timeout(constants::WAIT_FOR_TURN, async {
            while timeout(READ_TIMEOUT, self.history.is_absent(&approval.subject))
                .await
                .map_err(|_| GrantError::Unavailable)??
            {
                sleep(REFRESH_INTERVAL).await;
            }
            self.watch_turn(pins).await
        })
        .await
        .map_err(|_| GrantError::Denied)?
    }

    /// Resolve the scheduler's exact StartExecutionAttempt and monitor withdrawal.
    pub async fn watch_start(&self, pins: StartCommandPins) -> Result<ApprovedStartCommand, GrantError> {
        let (live, deadline) = self.watch(self.start(&pins)?).await?;
        Ok(ApprovedStartCommand { pins, live, deadline })
    }

    /// Resolve the exit observer's exact EndExecutionAttempt and monitor withdrawal.
    pub async fn watch_end(&self, pins: EndCommandPins) -> Result<ApprovedEndCommand, GrantError> {
        let (live, deadline) = self.watch(self.end(&pins)?).await?;
        Ok(ApprovedEndCommand { pins, live, deadline })
    }

    /// Resolve recovered exit pins after supervisor loss and monitor withdrawal.
    pub async fn watch_recovered_exit(&self, pins: RecoveredExitPins) -> Result<ApprovedRecoveredExit, GrantError> {
        let (live, deadline) = self.watch(self.recovered_exit(&pins)?).await?;
        Ok(ApprovedRecoveredExit { pins, live, deadline })
    }

    async fn watch(&self, approval: Approval) -> Result<(watch::Receiver<bool>, Instant), GrantError> {
        let history = self.history.clone();
        let read = history.current(&approval.subject, &approval.digest);
        let expected = timeout(READ_TIMEOUT, read)
            .await
            .map_err(|_| GrantError::Unavailable)??;
        let end = deadline(expected.1)?;
        let (owner, live) = watch::channel(true);
        // The sender belongs exclusively to this observation. It can only
        // transition to false. Closing the last receiver releases the task.
        tokio::spawn(async move {
            let refresh = async {
                loop {
                    sleep(REFRESH_INTERVAL).await;
                    let read = history.current(&approval.subject, &approval.digest);
                    if !matches!(timeout(READ_TIMEOUT, read).await, Ok(Ok(row)) if row == expected)
                        || deadline(expected.1).is_err()
                    {
                        break;
                    }
                }
            };
            tokio::select! {
                () = owner.closed() => return,
                () = sleep_until(end.into()) => {},
                () = refresh => {},
            }
            owner.send_replace(false);
        });
        Ok((live, end))
    }
}
