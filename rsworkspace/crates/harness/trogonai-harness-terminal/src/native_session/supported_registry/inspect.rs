//! Reads what a session is: its shell, working directory and command.
//! Resident and non-resident sessions take separate paths, matching every
//! other dispatch function in `supported_registry.rs`: a resident session
//! answers through `Session::inspect_action`; a non-resident session is
//! opened from disk through `ProfileStore::open_terminal` and answered from
//! its `DurableSession` instead.

use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_types::time::UnixMillis;

use crate::lifecycle::Action;
use crate::request::InspectRequest;
use crate::result::{ActionOutcome, ActionResult, InspectResult, StructuredErrorCode};
use crate::store::durable_session::{OwnerCatalogVerifier, StoreError};
use crate::store::profile_store::{ProfileStore, ResidentDurable};
use crate::text::{AuthorityText, CommandText, NotBoundedTextError, ShellPath};

use super::super::facts::projected_facts;
use super::super::registry::SupportedRegistry;
use super::{ActionFaultCode, action_error, registry};

pub(crate) async fn inspect(
    registry: &mut SupportedRegistry<'_>,
    profile: &mut ProfileStore,
    request: &InspectRequest,
    catalog: &dyn OwnerCatalogVerifier,
    processes: &dyn BackgroundProcesses,
    now: UnixMillis,
) -> ActionOutcome {
    if let Some(reference) = registry.find(&request.session_id).await {
        let outcome = resident_inspect(&reference.session, request, catalog, processes, now).await;
        registry.release_reference(reference.index, &reference.session);
        return outcome;
    }

    let handle = match profile.open_terminal(&request.session_id).await {
        Ok(handle) => handle,
        Err(_error) => {
            return registry::failure(
                Action::Inspect,
                StructuredErrorCode::SessionNotFound,
                Some(request.session_id.clone()),
            );
        }
    };
    let Some(claim) = request.authority.as_ref() else {
        profile.release_terminal(&request.session_id);
        return registry::failure(
            Action::Inspect,
            StructuredErrorCode::AuthorityDenied,
            Some(request.session_id.clone()),
        );
    };

    let outcome = {
        let mut guard = handle.lock().await;
        match durable_inspect(&mut *guard, claim, catalog, processes, now).await {
            Ok(result) => ActionOutcome::Success(ActionResult::Inspect(Box::new(result))),
            Err(error) => action_error(Action::Inspect, request.session_id.clone(), &error),
        }
    };
    profile.release_terminal(&request.session_id);
    outcome
}

async fn resident_inspect(
    session: &super::SessionHandle,
    request: &InspectRequest,
    catalog: &dyn OwnerCatalogVerifier,
    processes: &dyn BackgroundProcesses,
    now: UnixMillis,
) -> ActionOutcome {
    let Some(claim) = request.authority.as_ref() else {
        return registry::failure(
            Action::Inspect,
            StructuredErrorCode::AuthorityDenied,
            Some(request.session_id.clone()),
        );
    };
    let mut guard = session.lock().await;
    match guard.inspect_action(claim, catalog, processes, now).await {
        Ok(result) => ActionOutcome::Success(ActionResult::Inspect(Box::new(result))),
        Err(error) => action_error(Action::Inspect, request.session_id.clone(), &error),
    }
}

/// The disk-arm counterpart to `Session::inspect_action`, operating on a
/// [`ResidentDurable`] loaded straight from `ProfileStore::open_terminal`
/// rather than a live [`super::super::session::Session`].
#[derive(Debug, thiserror::Error)]
pub(crate) enum InspectDurableError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    NotBoundedText(#[from] NotBoundedTextError),
}

impl ActionFaultCode for InspectDurableError {
    fn action_fault_code(&self) -> StructuredErrorCode {
        match self {
            Self::Store(error) => error.action_fault_code(),
            Self::NotBoundedText(_) => StructuredErrorCode::InvalidRequest,
        }
    }
}

async fn durable_inspect(
    durable: &mut dyn ResidentDurable,
    claim: &crate::authority::AuthorityClaim,
    catalog: &dyn OwnerCatalogVerifier,
    processes: &dyn BackgroundProcesses,
    now: UnixMillis,
) -> Result<InspectResult, InspectDurableError> {
    let state = durable.durable_mut();
    let authorization = state.authorize(claim, Action::Inspect, catalog, processes, now).await?;
    let record = state.record();
    let shell = ShellPath::new(record.shell.clone())?;
    let cwd = AuthorityText::new(record.cwd.clone())?;
    let command = record.command.clone().map(CommandText::new).transpose()?;
    let facts = projected_facts(state.facts(), &authorization);
    Ok(InspectResult {
        session: facts,
        shell,
        cwd,
        command,
    })
}

#[cfg(test)]
mod tests;
