use serde::Serialize;
use trogon_sandbox_contract::LeaseError;

/// The v2 stop policy for a persistent sandbox. An idle expiry of -1 clears the project's default.
#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct LifecyclePolicy {
    timeout_seconds: i32,
    on_timeout: &'static str,
    idle_expiry_seconds: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    on_idle_timeout: Option<&'static str>,
    wake_on_request: bool,
}

impl LifecyclePolicy {
    pub(crate) fn new(
        ttl_seconds: u32,
        idle_seconds: Option<u32>,
        native_minutes: Option<u32>,
    ) -> Result<Self, LeaseError> {
        let timeout_seconds = i32::try_from(ttl_seconds)
            .ok()
            .filter(|seconds| *seconds > 0)
            .ok_or_else(|| LeaseError::InvalidSpec {
                reason: "Daytona requires a positive timeout of at most 2147483647 seconds".to_owned(),
            })?;
        let idle = native_minutes
            .map(|minutes| minutes.saturating_mul(60))
            .or(idle_seconds);
        let idle_expiry_seconds = match idle {
            None | Some(0) => -1,
            Some(seconds) => i32::try_from(seconds.max(60)).map_err(|_| LeaseError::InvalidSpec {
                reason: "Daytona idle expiry must be at most 2147483647 seconds".to_owned(),
            })?,
        };
        Ok(Self {
            timeout_seconds,
            on_timeout: "stop",
            idle_expiry_seconds,
            on_idle_timeout: (idle_expiry_seconds > 0).then_some("stop"),
            wake_on_request: false,
        })
    }
}

#[cfg(test)]
mod tests;
