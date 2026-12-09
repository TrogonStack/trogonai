//! The per-request decider and the requests it may hold, as the daemon reads
//! them from the environment and starts them.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use trogon_sandbox_contract::LeaseId;
use trogon_sandbox_egress_proxy::decider::{DeciderLimits, NatsDeciderTransport};
use trogon_sandbox_egress_proxy::held_requests::{DEFAULT_MAX_HELD, DEFAULT_MAX_HELD_BYTES};
use trogon_sandbox_egress_proxy::{ActivityLog, HeldRequests, HoldLimits, RequestDecider};

use super::ViolationEventsConfig;
use super::constants::{
    HOLD_TIMEOUT_MS_ENV_VAR, MAX_HELD_BYTES_ENV_VAR, MAX_HELD_ENV_VAR, REQUEST_DECIDER_MAX_IN_FLIGHT_ENV_VAR,
    REQUEST_DECIDER_TIMEOUT_MS_ENV_VAR, VIOLATION_LEASE_ID_ENV_VAR, VIOLATION_NATS_URL_ENV_VAR,
};
use super::decider_limits_env::{decider_limits, number};

/// Asks about each request on the violation events' NATS server and lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RequestDeciderConfig {
    pub(super) lease_id: LeaseId,
    pub(super) limits: DeciderLimits,
    pub(super) holds: Option<HoldLimits>,
}

impl RequestDeciderConfig {
    /// `None` unless [`REQUEST_DECIDER_TIMEOUT_MS_ENV_VAR`] is set.
    pub(super) fn from_env(
        get_env: &impl Fn(&str) -> Option<String>,
        events: Option<&ViolationEventsConfig>,
    ) -> Result<Option<Self>, String> {
        let Some(limits) = decider_limits(
            get_env,
            REQUEST_DECIDER_TIMEOUT_MS_ENV_VAR,
            REQUEST_DECIDER_MAX_IN_FLIGHT_ENV_VAR,
        )?
        else {
            if get_env(HOLD_TIMEOUT_MS_ENV_VAR).is_some() {
                return Err(format!(
                    "{HOLD_TIMEOUT_MS_ENV_VAR} needs {REQUEST_DECIDER_TIMEOUT_MS_ENV_VAR}"
                ));
            }
            return Ok(None);
        };
        let Some(events) = events else {
            return Err(format!(
                "{REQUEST_DECIDER_TIMEOUT_MS_ENV_VAR} needs {VIOLATION_NATS_URL_ENV_VAR} and {VIOLATION_LEASE_ID_ENV_VAR}"
            ));
        };
        let holds = match number::<u64>(get_env, HOLD_TIMEOUT_MS_ENV_VAR)? {
            None => None,
            Some(hold_ms) => Some(
                HoldLimits::new(
                    Duration::from_millis(hold_ms),
                    number(get_env, MAX_HELD_ENV_VAR)?.unwrap_or(DEFAULT_MAX_HELD),
                    number(get_env, MAX_HELD_BYTES_ENV_VAR)?.unwrap_or(DEFAULT_MAX_HELD_BYTES),
                )
                .map_err(|err| format!("{HOLD_TIMEOUT_MS_ENV_VAR} and {MAX_HELD_ENV_VAR}: {err}"))?,
            ),
        };
        Ok(Some(Self {
            lease_id: events.lease_id.clone(),
            limits,
            holds,
        }))
    }

    /// The request decider over `client`, showing `activity` with each
    /// question and, with holds configured, taking held verdicts on `client`.
    pub(super) async fn start(
        &self,
        client: async_nats::Client,
        activity: Arc<ActivityLog>,
    ) -> io::Result<RequestDecider> {
        let decider = RequestDecider::new(
            self.lease_id.clone(),
            Arc::new(NatsDeciderTransport::new(client.clone())),
            self.limits,
        )
        .with_activity(activity);
        let Some(limits) = self.holds else {
            return Ok(decider);
        };
        let held = Arc::new(HeldRequests::new(self.lease_id.clone(), limits));
        Arc::clone(&held)
            .serve_nats(client)
            .await
            .map_err(|err| io::Error::other(format!("failed to subscribe for held verdicts: {err}")))?;
        Ok(decider.holding(held))
    }
}
