//! Reducing what is known about one server's four catalogs to the single line a
//! person reads.
//!
//! A server publishes tools, resources, resource templates and prompts, and
//! each is cached separately with its own lifetime and its own refresh history.
//! What a person wants to know is one thing: whether this server can be relied
//! on right now. So the four are folded into one answer, and the fold is
//! deliberately pessimistic. The worst of the four is what gets reported,
//! because a server three of whose catalogs are current and one of whose
//! refreshes keeps failing is a server with a problem.

use crate::feature_cache::{SnapshotMetadata, effective_freshness};
use trogonai_harness_text::TerminalSafe;

use crate::health::{AuthenticationState, CacheFreshness, ConnectionState, ServerStatus};
use crate::server_runtime::server_snapshot::ServerConfigFacts;

mod constants;
use constants::NAME_ECHO_LIMIT;

/// How current each of a server's four catalogs is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CatalogMetadata {
    /// The tool catalog.
    pub tools: Option<SnapshotMetadata>,
    /// The resource catalog.
    pub resources: Option<SnapshotMetadata>,
    /// The resource template catalog.
    pub resource_templates: Option<SnapshotMetadata>,
    /// The prompt catalog.
    pub prompts: Option<SnapshotMetadata>,
}

/// How bad a freshness is, for the purpose of picking the worst of several.
///
/// The order is not the order the states are declared in: nothing cached ranks
/// below cached-and-current, because a server that has published nothing yet is
/// less of a worry than one whose last refresh failed.
const fn cache_freshness_rank(value: CacheFreshness) -> u8 {
    match value {
        CacheFreshness::Unavailable => 0,
        CacheFreshness::Fresh => 1,
        CacheFreshness::Stale => 2,
        CacheFreshness::Refreshing => 3,
        CacheFreshness::FailedRefresh => 4,
    }
}

impl CatalogMetadata {
    fn each(&self) -> [Option<SnapshotMetadata>; 4] {
        [self.tools, self.resources, self.resource_templates, self.prompts]
    }

    /// The worst freshness any of the four catalogs is in.
    ///
    /// A catalog nothing has been cached for is skipped rather than counted as
    /// unavailable, so a server that publishes only tools is not permanently
    /// reported as having nothing cached on account of the three catalogs it
    /// never had.
    pub fn aggregate_cache_freshness(&self, now_ms: u64, invalidated: bool) -> CacheFreshness {
        let mut result = CacheFreshness::Unavailable;
        for metadata in self.each().iter().flatten() {
            let current = match effective_freshness(metadata, now_ms, invalidated) {
                crate::feature_cache::Freshness::Fresh => CacheFreshness::Fresh,
                crate::feature_cache::Freshness::Stale => CacheFreshness::Stale,
                crate::feature_cache::Freshness::Refreshing => CacheFreshness::Refreshing,
                crate::feature_cache::Freshness::FailedRefresh => CacheFreshness::FailedRefresh,
            };
            if cache_freshness_rank(current) > cache_freshness_rank(result) {
                result = current;
            }
        }
        result
    }

    /// How many attempts in a row have failed, counting restarts and refreshes
    /// together.
    ///
    /// They are counted together because a person deciding whether to keep
    /// waiting does not care which of the two kept failing.
    pub fn aggregate_retry_attempt(&self, restart_attempts: u8) -> u8 {
        self.each()
            .iter()
            .flatten()
            .fold(restart_attempts, |attempt, metadata| {
                attempt.max(metadata.refresh_attempt)
            })
    }

    /// The soonest any of the four will be tried again.
    ///
    /// A retry time of zero means nothing is scheduled rather than "now", so it
    /// is skipped: taking it literally would report every server with one
    /// unscheduled catalog as about to retry immediately.
    pub fn aggregate_next_retry(&self) -> Option<u64> {
        self.each()
            .iter()
            .flatten()
            .map(|metadata| metadata.retry_at_ms)
            .filter(|retry_at_ms| *retry_at_ms != 0)
            .min()
    }
}

/// What is said about a server that refused the agent's workload grant, after
/// the server is named. Signing in is no remedy, so no command is offered.
pub(crate) const WORKLOAD_GRANT_REFUSED: &str = "refused this agent's workload authorization grant. Signing in will not help: \
     the agent platform or the server's administrator has to fix it.";

/// What a person should do about a server that is not working, when there is
/// something to do.
///
/// The order is the order of what blocks what. A server switched off cannot be
/// authenticated, and a server that has not been authenticated has not really
/// failed to connect yet, so each is only reported once the ones before it are
/// ruled out. The command to authenticate names the server, with anything that
/// could drive a terminal taken out of the name.
#[must_use]
pub fn health_failure_for_state(
    config: &ServerConfigFacts,
    connection: ConnectionState,
    authentication: AuthenticationState,
    name: &str,
) -> Option<String> {
    match ServerStatus::classify(connection, authentication, false) {
        ServerStatus::Disabled if config.required => {
            Some("Enable this required server or mark it optional.".to_owned())
        }
        ServerStatus::NeedsAuth if config.workload_grant => Some(format!("The server {WORKLOAD_GRANT_REFUSED}")),
        ServerStatus::NeedsAuth => Some(format!(
            "Authentication is required or the saved credentials lack access; run /mcp auth {} --open and check server permissions.",
            TerminalSafe::encode(name.as_bytes(), NAME_ECHO_LIMIT).into_string()
        )),
        ServerStatus::Failed => {
            Some("Connection or discovery failed; check the trusted profile configuration and trace logs.".to_owned())
        }
        ServerStatus::Disabled
        | ServerStatus::Connecting
        | ServerStatus::Ready
        | ServerStatus::Unavailable
        | ServerStatus::OnDemand => None,
    }
}

#[cfg(test)]
mod tests;
