use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tokio::time::Instant;
use trogon_sandbox_contract::{LeaseAttemptIdentity, LostLeaseAnswer, LostLeaseOutcome};

use crate::constants::{LOST_REREPORT_AFTER, MAX_LOST_PER_REQUEST};
use crate::{AttemptLedger, AttemptLedgerError, AuthorityStats};

/// The lost attempts a guard reports to the broker, and what it does with the broker's answers.
///
/// A report goes out on every check until the broker answers. An attempt the broker is releasing waits
/// [`LOST_REREPORT_AFTER`] before it is reported again, since the broker's own cleanup is on its way. One the broker
/// has finished, or has not heard of in `confirmations` consecutive answers, is settled in the ledger when its
/// backend was recorded gone; one whose backend may still exist stays held, for the cleanup or purge that tears it
/// down.
pub(crate) struct LostLeaseReports {
    ledger: Arc<AttemptLedger>,
    quiet_since: HashMap<LeaseAttemptIdentity, Instant>,
    unknown_strikes: HashMap<LeaseAttemptIdentity, u32>,
}

impl LostLeaseReports {
    /// Reports over the lost attempts in `ledger`.
    pub(crate) fn new(ledger: Arc<AttemptLedger>) -> Self {
        Self {
            ledger,
            quiet_since: HashMap::new(),
            unknown_strikes: HashMap::new(),
        }
    }

    /// The lost attempts to report on this check, at most [`MAX_LOST_PER_REQUEST`].
    pub(crate) async fn due(&mut self, now: Instant) -> Result<Vec<LeaseAttemptIdentity>, AttemptLedgerError> {
        let lost: Vec<LeaseAttemptIdentity> = self
            .ledger
            .lost_leases()
            .await?
            .into_iter()
            .map(|state| state.identity)
            .collect();
        let present: HashSet<&LeaseAttemptIdentity> = lost.iter().collect();
        self.quiet_since.retain(|identity, _| present.contains(identity));
        self.unknown_strikes.retain(|identity, _| present.contains(identity));
        let mut due: Vec<LeaseAttemptIdentity> = lost
            .into_iter()
            .filter(|identity| {
                self.quiet_since
                    .get(identity)
                    .is_none_or(|since| now.saturating_duration_since(*since) >= LOST_REREPORT_AFTER)
            })
            .collect();
        due.truncate(MAX_LOST_PER_REQUEST);
        Ok(due)
    }

    /// Acts on the broker's answers to the attempts in `reported`. An answer about an attempt that was not reported
    /// is ignored.
    pub(crate) async fn apply(
        &mut self,
        reported: &[LeaseAttemptIdentity],
        answers: &[LostLeaseAnswer],
        now: Instant,
        confirmations: u32,
        stats: &AuthorityStats,
    ) {
        for answer in answers {
            let identity = &answer.identity;
            if !reported.contains(identity) {
                continue;
            }
            let settle = match answer.outcome {
                LostLeaseOutcome::Retry => false,
                LostLeaseOutcome::Releasing => {
                    self.quiet_since.insert(identity.clone(), now);
                    false
                }
                LostLeaseOutcome::Ended => true,
                LostLeaseOutcome::Unknown => {
                    let strikes = self.unknown_strikes.entry(identity.clone()).or_insert(0);
                    *strikes += 1;
                    *strikes >= confirmations
                }
            };
            if settle || answer.outcome != LostLeaseOutcome::Unknown {
                self.unknown_strikes.remove(identity);
            }
            if settle {
                self.settle(identity, now, stats).await;
            }
        }
    }

    async fn settle(&mut self, identity: &LeaseAttemptIdentity, now: Instant, stats: &AuthorityStats) {
        match self.ledger.settle_lost(identity).await {
            Ok(true) => {
                AuthorityStats::bump(&stats.lost_settled);
                self.quiet_since.remove(identity);
            }
            // The backend may still exist, so the row stays for the cleanup that tears it down; reporting it again
            // on every check would change nothing.
            Ok(false) => {
                self.quiet_since.insert(identity.clone(), now);
            }
            Err(error) => {
                tracing::warn!(lease_id = %identity.lease_id.as_str(), %error,
                    "settling a lost lease failed; reporting it again");
            }
        }
    }
}
