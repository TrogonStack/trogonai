//! Renewing the credential a running turn is sending.
//!
//! Only a signed-in session has a token that renewing could change, so every
//! other source is left alone. A renewal that fails is not an error the turn
//! carries: the turn still has the credential it has been using, and what a
//! failure changes is only what is written to the trace.

use trogonai_harness_auth::CredentialRefreshMode;
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::trace_event;
use trogonai_harness_types::{Credential, CredentialSource};

use crate::runtime_deps::GatewayCredentialRefresher;

use crate::constants::GATEWAY_TRACE_SCOPE;

/// The credential a running turn is sending.
#[derive(Debug)]
pub struct RunningCredential<'turn> {
    /// Where this turn's credential came from.
    pub source: Option<CredentialSource>,
    /// The credential every request of this turn has gone out with.
    pub active: &'turn Credential,
}

/// What renewing produced.
#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub struct RenewedCredential {
    /// The credential the rest of the turn goes out with.
    pub credential: Credential,
}

/// Renews this turn's credential, when it is one renewing could change.
///
/// Answers with nothing whenever the turn keeps the credential it has, which
/// covers a source renewing cannot change, a host with nothing to renew with, a
/// renewal that came back empty, and a renewal that failed.
pub async fn renew_running_credential(
    refresher: Option<&dyn GatewayCredentialRefresher>,
    running: RunningCredential<'_>,
    mode: CredentialRefreshMode,
    tracer: &Tracer,
    context: TraceContext,
) -> Option<RenewedCredential> {
    let source = running.source?;
    if source != CredentialSource::TrogonaiLogin {
        return None;
    }
    let refreshed = match refresher?.refresh(source, mode).await {
        Ok(refreshed) => refreshed?,
        Err(error) => {
            trace_event!(
                tracer,
                GATEWAY_TRACE_SCOPE,
                "credential_refresh_failed",
                context,
                "source={source} mode={} err={}",
                mode.label(),
                error.name()
            );
            return None;
        }
    };

    trace_event!(
        tracer,
        GATEWAY_TRACE_SCOPE,
        "credential_refreshed",
        context,
        "source={source} mode={}",
        mode.label()
    );
    Some(RenewedCredential { credential: refreshed })
}

#[cfg(test)]
mod tests;
