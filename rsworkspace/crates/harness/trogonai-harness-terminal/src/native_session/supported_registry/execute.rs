//! Two things about this file's shape are worth recording up front:
//!
//! The `ActionFaultCode` impls for `WriteActionError`, `InspectActionError`,
//! `ResizeActionError`, `SignalActionError`, `CloseActionError` and
//! `ScreenActionError` all live on [`super::super::session::actions`] and
//! [`super::super::session::output`]'s own module (`session/actions.rs`),
//! not here: every one of those types is declared inside a private
//! submodule of `session`, which this module does not descend from, so no
//! `use` or `impl` path written here can name any of them. Calling a
//! `pub(crate)` method that *returns* one of those types works fine from
//! anywhere `Session` itself is reachable, since method resolution and `E`'s
//! inference in `with_session::<F, Fut, E>` never require spelling the
//! concrete error type; only an explicit `impl Trait for Type` block does,
//! and only `session/actions.rs` (and, for `ScreenActionError`, the same
//! file, reaching into its sibling `session/output.rs`) can write one. The
//! sole error type genuinely new to this file is [`ExecuteError`], below,
//! which never names the `E` it wraps.

use trogonai_harness_host::CancelToken;
use trogonai_harness_host::Clock;
use trogonai_harness_host::Timer;
use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_host::process_lineage::ProcessLineage;
use trogonai_harness_types::time::UnixMillis;

use crate::lifecycle::Action;
use crate::request::ActionRequest;
use crate::result::{ActionOutcome, ActionResult, StructuredErrorCode};
use crate::store::durable_session::OwnerCatalogVerifier;
use crate::store::profile_store::ProfileStore;
use crate::tmux_session::BackendSeams as TmuxBackendSeams;

use crate::operation::Step;

use super::super::actions::read_action;
use super::super::registry::SupportedRegistry;
use super::{
    ActionFaultCode, Pending, action_error, begin_start, begin_wait, close, inspect, list, read, registry, screen,
    with_session,
};

/// Wraps whatever error a `with_session` closure below raises, adding a
/// cancellation the wrapped type has no variant of its own for.
///
/// Generic rather than named per call site so that `E` is always inferred
/// from the closure's own `Result`, never spelled out: the concrete types
/// this wraps (such as `WriteActionError`) are declared in a private
/// submodule of `session` this file does not descend from and so cannot
/// name (see the module doc).
pub(crate) enum ExecuteError<E> {
    /// The wrapped action itself failed.
    Action(E),
    /// The caller's cancel token was already set when the action ran.
    Cancelled,
}

impl<E: ActionFaultCode> ActionFaultCode for ExecuteError<E> {
    fn action_fault_code(&self) -> StructuredErrorCode {
        match self {
            Self::Action(error) => error.action_fault_code(),
            Self::Cancelled => StructuredErrorCode::Cancelled,
        }
    }
}

/// Runs one already-authorized [`ActionRequest`] as far as a registry lock,
/// held once, can take it.
///
/// See the module doc for how `begin_start` and `inspect::inspect` are wired in, and for where
/// `Resize`'s profile-capacity view comes from. `Start`, `Wait`, and resident `Close` can
/// return [`Step::Pending`], so their waits do not retain registry access. Other actions
/// complete here.
///
/// # Errors
///
/// This never itself fails; every branch produces an [`ActionOutcome`],
/// success or failure, the same as every other dispatch function in
/// `supported_registry.rs`.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors executeAuthorized's own breadth of per-action host seams, \
              folded into one dispatcher rather than split arbitrarily"
)]
pub(crate) async fn begin_authorized<'host>(
    registry: &mut SupportedRegistry<'host>,
    profile: &mut ProfileStore,
    request: ActionRequest,
    catalog: &'host dyn OwnerCatalogVerifier,
    processes: &'host dyn BackgroundProcesses,
    lineage: &'host dyn ProcessLineage,
    clock: &'host dyn Clock,
    timer: &'host dyn Timer,
    cancel: &CancelToken,
    tmux_seams: &'host TmuxBackendSeams<'host>,
    now: UnixMillis,
) -> Step<Pending<'host>> {
    match request {
        ActionRequest::Start(request) => {
            begin_start(registry, profile, &request, lineage, processes, cancel, now).await
        }

        ActionRequest::Read(request) => Step::Done({
            let request = &request;
            read(
                registry,
                profile,
                request,
                catalog,
                processes,
                now,
                move |handle| async move {
                    let Some(claim) = request.authority.as_ref() else {
                        return registry::failure(
                            Action::Read,
                            StructuredErrorCode::AuthorityDenied,
                            Some(request.session_id.clone()),
                        );
                    };
                    let mut guard = handle.lock().await;
                    match read_action(guard.durable_mut(), request.cursor, claim, catalog, processes, now).await {
                        Ok(result) => ActionOutcome::Success(ActionResult::Read(Box::new(result))),
                        Err(error) => action_error(Action::Read, request.session_id.clone(), &error),
                    }
                },
            )
            .await
        }),

        ActionRequest::Screen(request) => Step::Done({
            let request = &request;
            screen(
                registry,
                profile,
                request,
                catalog,
                processes,
                now,
                move |handle| async move {
                    let Some(claim) = request.authority.as_ref() else {
                        return registry::failure(
                            Action::Screen,
                            StructuredErrorCode::AuthorityDenied,
                            Some(request.session_id.clone()),
                        );
                    };
                    let mut guard = handle.lock().await;
                    match guard.screen_action(claim, catalog, processes, now).await {
                        Ok(result) => ActionOutcome::Success(ActionResult::Screen(Box::new(result))),
                        Err(error) => action_error(Action::Screen, request.session_id.clone(), &error),
                    }
                },
            )
            .await
        }),

        ActionRequest::Write(request) => Step::Done({
            let request = &request;
            let Some(claim) = request.authority.as_ref() else {
                return Step::Done(registry::failure(
                    Action::Write,
                    StructuredErrorCode::AuthorityDenied,
                    Some(request.session_id.clone()),
                ));
            };
            super::write(
                registry,
                profile,
                request,
                catalog,
                processes,
                cancel,
                now,
                move |handle| async move {
                    if cancel.is_cancelled() {
                        return Err(ExecuteError::Cancelled);
                    }
                    let mut guard = handle.lock().await;
                    guard
                        .write_action(request.intent.clone(), claim, catalog, processes, tmux_seams, now)
                        .await
                        .map(|result| ActionResult::Write(Box::new(result)))
                        .map_err(ExecuteError::Action)
                },
            )
            .await
        }),

        ActionRequest::Wait(request) => {
            begin_wait(
                registry, profile, &request, clock, timer, cancel, catalog, processes, now,
            )
            .await
        }

        ActionRequest::Inspect(request) => {
            Step::Done(inspect::inspect(registry, profile, &request, catalog, processes, now).await)
        }

        ActionRequest::List(filters) => Step::Done(list(registry, profile, &filters, processes, clock).await),

        ActionRequest::Resize(request) => Step::Done({
            let request = &request;
            let Some(claim) = request.authority.as_ref() else {
                return Step::Done(registry::failure(
                    Action::Resize,
                    StructuredErrorCode::AuthorityDenied,
                    Some(request.session_id.clone()),
                ));
            };
            let profile_capacity = registry.seams.profile_capacity;
            with_session(
                registry,
                Action::Resize,
                &request.session_id,
                move |handle| async move {
                    let mut guard = handle.lock().await;
                    guard
                        .resize_action(
                            claim,
                            catalog,
                            processes,
                            request.dimensions,
                            tmux_seams,
                            profile_capacity,
                            now,
                        )
                        .await
                        .map(|result| ActionResult::Resize(Box::new(result)))
                },
            )
            .await
        }),

        ActionRequest::Signal(request) => Step::Done({
            let request = &request;
            let Some(claim) = request.authority.as_ref() else {
                return Step::Done(registry::failure(
                    Action::Signal,
                    StructuredErrorCode::AuthorityDenied,
                    Some(request.session_id.clone()),
                ));
            };
            with_session(
                registry,
                Action::Signal,
                &request.session_id,
                move |handle| async move {
                    let mut guard = handle.lock().await;
                    guard
                        .signal_action(claim, catalog, processes, lineage, request.signal, now)
                        .await
                        .map(|result| ActionResult::Signal(Box::new(result)))
                },
            )
            .await
        }),

        ActionRequest::Close(request) => {
            if let Some(reference) = registry.find(&request.session_id).await {
                let reference = registry.own_reference(reference);
                let handle = std::rc::Rc::clone(&reference.session);
                let future = Box::pin(async move {
                    let Some(claim) = request.authority.as_ref() else {
                        return registry::failure(
                            Action::Close,
                            StructuredErrorCode::AuthorityDenied,
                            Some(request.session_id.clone()),
                        );
                    };
                    match super::super::session::Session::close_action(
                        &handle,
                        claim,
                        catalog,
                        processes,
                        lineage,
                        request.policy,
                        clock,
                        timer,
                        tmux_seams,
                        now,
                    )
                    .await
                    {
                        Ok(result) => ActionOutcome::Success(ActionResult::Close(Box::new(result))),
                        Err(error) => action_error(Action::Close, request.session_id.clone(), &error),
                    }
                });
                Step::Pending(Pending::Close(super::PendingClose {
                    _reference: reference,
                    future,
                }))
            } else {
                Step::Done(
                    close(registry, profile, &request, catalog, processes, now, |_| async {
                        unreachable!("the resident was already selected")
                    })
                    .await,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests;
