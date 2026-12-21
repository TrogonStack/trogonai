//! Credential-free stream-provider loader with exact host request admission.

#![allow(refining_impl_trait_reachable, reason = "generated async host traits")]

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, RequestData, StreamEvent, ToolSelection,
};
use trogonai_harness_host::{CancelToken, clock::Clock};
use trogonai_harness_types::{ModelId, ProviderId};
use wasmtime::{
    Engine,
    component::{Accessor, Component, HasSelf, Linker, Resource, ResourceTable},
};

use super::{BaseState, RoleLimits, RoleState, Runtime, bounded, load};
use crate::host_provider_adapter::HostProviderAdmission;
use crate::host_provider_service::{HostProviderBackend, HostProviderLease};
use crate::invocation_adapter::InvocationAdapter;
use crate::provider_conversion::{completion_from_wit, error_from_wit, request_to_wit};
use crate::{Capability, ComponentProfile, ComponentRole, InvocationInput};

/// Generated stream-provider bindings, sharing canonical ABI types and invocation resources.
#[allow(missing_docs)]
pub mod bindings;
use crate::provider_component::trogonstack::trogonai_provider::types as wit;
use bindings::trogonstack::trogonai_provider::provider_admission as admission;
use futures_util::StreamExt;
use std::task::Poll;
use wasmtime::component::StreamResult;

struct Gate {
    proof: Arc<HostProviderAdmission>,
    cancel: CancelToken,
}

struct State {
    base: BaseState,
    invocation: InvocationAdapter,
    table: ResourceTable,
    lease: HostProviderLease,
    route: ProviderId,
    clock: Arc<dyn Clock>,
}
impl RoleState for State {
    fn base(&mut self) -> &mut BaseState {
        &mut self.base
    }
}
impl admission::Host for State {}
impl State {
    fn admit(&mut self, resource: Resource<admission::Admission>) -> Result<(), admission::AdmissionError> {
        if self.base.cancel.is_cancelled() {
            return Err(admission::AdmissionError::Cancelled);
        }
        self.lease
            .validate(self.route, now(self.clock.as_ref()))
            .map_err(|_| admission::AdmissionError::Stale)?;
        let gate = self
            .table
            .get(&Resource::<Gate>::new_borrow(resource.rep()))
            .map_err(|_| admission::AdmissionError::Missing)?;
        if gate.cancel.is_cancelled() {
            return Err(admission::AdmissionError::Cancelled);
        }
        gate.proof
            .admit()
            .map_err(|_| admission::AdmissionError::AlreadyAdmitted)
    }
}
impl admission::HostAdmissionWithStore<State> for HasSelf<State> {
    fn admit(
        accessor: &Accessor<State, Self>,
        resource: Resource<admission::Admission>,
    ) -> impl Future<Output = Result<(), admission::AdmissionError>> + Send {
        std::future::ready(accessor.with(|mut access| access.get().admit(resource)))
    }
}
impl admission::HostAdmission for State {
    fn drop(&mut self, resource: Resource<admission::Admission>) -> wasmtime::Result<()> {
        self.table.delete(Resource::<Gate>::new_own(resource.rep()))?;
        Ok(())
    }
}

/// Host grant for exactly one route, model and invocation scope. It carries no secret.
#[derive(Clone)]
pub struct ProviderGrant {
    route: ProviderId,
    model: ModelId,
    scope: InvocationInput,
    lease: HostProviderLease,
    clock: Arc<dyn Clock>,
    cancel: CancelToken,
}
impl ProviderGrant {
    /// Binds the component to host-owned model/request/lease authority.
    pub fn new(
        route: ProviderId,
        model: ModelId,
        scope: InvocationInput,
        lease: HostProviderLease,
        clock: Arc<dyn Clock>,
        cancel: CancelToken,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(scope.call.is_none(), "provider scope cannot be a tool call");
        lease.validate(route, now(clock.as_ref()))?;
        let mut validation = InvocationAdapter::new(ComponentProfile::Provider);
        validation
            .authority()
            .grant(Capability::ProviderTurn)
            .map_err(|error| anyhow::anyhow!("provider capability: {error:?}"))?;
        validation
            .authority()
            .set_available(Capability::ProviderTurn, true)
            .map_err(|error| anyhow::anyhow!("provider availability: {error:?}"))?;
        let invocation = validation
            .begin(scope.clone(), Capability::ProviderTurn)
            .map_err(|error| anyhow::anyhow!("provider invocation scope: {error:?}"))?;
        validation
            .drop_call(invocation)
            .map_err(|error| anyhow::anyhow!("provider scope release: {error:?}"))?;
        Ok(Self {
            route,
            model,
            scope,
            lease,
            clock,
            cancel,
        })
    }
}

/// Runnable stream-provider. HTTP imports and credential leases are never linked here.
/// Native events stream incrementally with one frame of host backpressure.
#[derive(Clone)]
pub struct ProviderComponent {
    engine: Engine,
    component: Component,
    active: Arc<std::sync::atomic::AtomicUsize>,
    grant: ProviderGrant,
    limits: RoleLimits,
}
impl ProviderComponent {
    /// Loads only the versioned credential-free stream-provider world.
    pub fn load(
        engine: &Engine,
        path: impl AsRef<Path>,
        grant: ProviderGrant,
        limits: RoleLimits,
    ) -> anyhow::Result<Self> {
        limits.validate()?;
        let component = load(
            engine,
            path.as_ref(),
            ComponentRole::Provider,
            &[
                "trogonstack:trogonai-provider/types@0.1.0",
                "trogonstack:trogonai-provider/provider-admission@0.1.0",
                "trogonstack:trogonai-invocation/types@0.1.0",
                "trogonstack:trogonai-invocation/invocation-context@0.1.0",
            ],
            "trogonstack:trogonai-provider/provider@0.1.0",
        )?;
        Ok(Self {
            engine: engine.clone(),
            component,
            active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            grant,
            limits,
        })
    }

    async fn instance(&self) -> anyhow::Result<(Runtime<State>, bindings::StreamProvider)> {
        self.grant
            .lease
            .validate(self.grant.route, now(self.grant.clock.as_ref()))?;
        let invocation = InvocationAdapter::new(ComponentProfile::Provider);
        invocation
            .authority()
            .grant(Capability::ProviderTurn)
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        invocation
            .authority()
            .set_available(Capability::ProviderTurn, true)
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        let mut runtime = Runtime::new(
            &self.engine,
            State {
                base: BaseState::new(self.limits, self.grant.cancel.clone())?,
                invocation,
                table: ResourceTable::new(),
                lease: self.grant.lease.clone(),
                route: self.grant.route,
                clock: Arc::clone(&self.grant.clock),
            },
        );
        let mut linker = Linker::new(&self.engine);
        crate::invocation_adapter::bindings::trogonstack::trogonai_invocation::invocation_context::add_to_linker::<
            State,
            HasSelf<InvocationAdapter>,
        >(&mut linker, |state| &mut state.invocation)?;
        admission::add_to_linker::<State, HasSelf<State>>(&mut linker, |state| state)?;
        let guest = bindings::StreamProvider::instantiate_async(&mut runtime.store, &self.component, &linker).await?;
        Ok((runtime, guest))
    }

    fn prepare(&self, request: RequestData) -> anyhow::Result<wit::TurnRequest> {
        anyhow::ensure!(
            request.model == self.grant.model,
            "provider model is outside admitted target"
        );
        self.grant
            .lease
            .validate(self.grant.route, now(self.grant.clock.as_ref()))?;
        anyhow::ensure!(!self.grant.cancel.is_cancelled(), "provider cancelled");
        let request = request_to_wit(&request)?;
        anyhow::ensure!(
            format!("{request:?}").len() as u64 <= self.grant.scope.max_input_bytes,
            "provider request exceeds scope"
        );
        Ok(request)
    }

    fn reserve(&self) -> anyhow::Result<ActiveGuard> {
        self.active
            .compare_exchange(
                0,
                1,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .map_err(|_| anyhow::anyhow!("provider scope already active"))?;
        Ok(ActiveGuard(Arc::clone(&self.active)))
    }

    fn spawn_prepared(&self, request: wit::TurnRequest, guard: ActiveGuard) -> anyhow::Result<EventStream> {
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|_| anyhow::anyhow!("provider component requires the native async runtime"))?;
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        let (complete, completion) = tokio::sync::oneshot::channel();
        let component = self.clone();
        let task = handle.spawn(async move {
            let result = tokio::select! {
                biased;
                () = sender.closed() => Ok(()),
                result = component.produce(request, sender.clone()) => result,
            };
            let error = result.err().map(|error| match error.downcast::<ProviderError>() {
                Ok(error) => error,
                Err(_) if component.grant.cancel.is_cancelled() => ProviderError::Cancelled,
                Err(error) => ProviderError::Malformed(error.to_string()),
            });
            drop(guard);
            let _ = complete.send(error);
        });
        Ok(Box::pin(LiveStream {
            receiver,
            completion,
            settled: false,
            task,
        }))
    }

    async fn produce(
        &self,
        request: wit::TurnRequest,
        sender: tokio::sync::mpsc::Sender<Result<StreamEvent, ProviderError>>,
    ) -> anyhow::Result<()> {
        let timeout = self
            .grant
            .scope
            .deadline_after
            .map_or(self.limits.timeout, |scope| scope.min(self.limits.timeout));
        let terminal = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let accepted_error = Arc::new(std::sync::Mutex::new(None));
        let result = bounded(timeout, self.grant.cancel.clone(), async {
            let (mut runtime, guest) = self.instance().await?;
            let context = runtime
                .store
                .data_mut()
                .invocation
                .begin(self.grant.scope.clone(), Capability::ProviderTurn)
                .map_err(|error| anyhow::anyhow!("invalid provider invocation: {error:?}"))?;
            let cancel = runtime
                .store
                .data()
                .invocation
                .cancel_token(&context)
                .map_err(|error| anyhow::anyhow!("provider cancellation: {error:?}"))?;
            let context = Resource::new_own(context.rep());
            let proof = Arc::new(HostProviderAdmission::default());
            let gate = runtime.store.data_mut().table.push(Gate {
                proof: Arc::clone(&proof),
                cancel: cancel.clone(),
            })?;
            let gate = Resource::new_own(gate.rep());
            runtime.store.data_mut().base.cancel = cancel.clone();
            let reader = tokio::select! {
                biased;
                result = runtime.store.run_concurrent(async |accessor| {
                    guest
                        .trogonstack_trogonai_provider_provider()
                        .call_stream_turn(accessor, context, request, gate)
                        .await
                }) => result.and_then(|result| result),
                () = cancel.cancelled() => return Err(ProviderError::Cancelled.into()),
            };
            let reader = match reader {
                Ok(result) => result.map_err(error_from_wit)?,
                Err(_) if cancel.is_cancelled() => return Err(ProviderError::Cancelled.into()),
                Err(error) => return Err(error.into()),
            };
            anyhow::ensure!(proof.was_admitted(), "provider bypassed host admission");
            let result = bounded(timeout, cancel.clone(), async {
                let (done, receive) = tokio::sync::oneshot::channel();
                let mut limits = self.limits;
                limits.output_bytes = limits
                    .output_bytes
                    .min(usize::try_from(self.grant.scope.max_result_bytes)?);
                reader.pipe(
                    &mut runtime.store,
                    Forward {
                        sender,
                        reserve: None,
                        frames: 0,
                        bytes: 0,
                        limits,
                        grant: self.grant.clone(),
                        cancel: cancel.clone(),
                        terminal: Arc::clone(&terminal),
                        accepted_error: Arc::clone(&accepted_error),
                        finished: false,
                        done: Some(done),
                    },
                )?;
                runtime.store.run_concurrent(async |_| receive.await).await???;
                Ok(())
            })
            .await;
            if terminal.load(std::sync::atomic::Ordering::Acquire) {
                return Ok(());
            }
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled.into());
            }
            result
        })
        .await;
        if terminal.load(std::sync::atomic::Ordering::Acquire) {
            Ok(())
        } else if let Some(error) = accepted_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            Err(error.into())
        } else {
            result
        }
    }

    /// Starts a bounded incremental stream under the exact host-held role scope.
    pub fn stream_request(&self, request: RequestData) -> anyhow::Result<EventStream> {
        let request = self.prepare(request)?;
        let guard = self.reserve()?;
        self.spawn_prepared(request, guard)
    }

    /// Number of active store owners for this exact provider scope.
    #[must_use]
    pub fn active_invocations(&self) -> usize {
        self.active.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Collects a finite direct invocation while using the same incremental production path.
    pub async fn turn(&self, request: RequestData) -> anyhow::Result<Vec<StreamEvent>> {
        let mut stream = self.stream_request(request)?;
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event?);
        }
        Ok(events)
    }
}

#[async_trait]
impl HostProviderBackend for ProviderComponent {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        let _guard = self
            .reserve()
            .map_err(|error| ProviderError::Malformed(error.to_string()))?;
        bounded(self.limits.timeout, self.grant.cancel.clone(), async {
            let (mut runtime, guest) = self.instance().await?;
            let models = runtime
                .store
                .run_concurrent(async |accessor| {
                    guest
                        .trogonstack_trogonai_provider_provider()
                        .call_models(accessor)
                        .await
                })
                .await??
                .map_err(error_from_wit)?;
            anyhow::ensure!(
                models.len() <= self.limits.frames && models.iter().all(|model| model == self.grant.model.as_str()),
                "provider advertised outside admitted model"
            );
            Ok(models.into_iter().map(ModelId::new).collect::<Result<_, _>>()?)
        })
        .await
        .map_err(|error| ProviderError::Malformed(error.to_string()))
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        tokio::runtime::Handle::try_current()
            .map_err(|_| ProviderError::Malformed("provider component requires the native async runtime".to_owned()))?;
        let request = self
            .prepare(native_request(request)?)
            .map_err(|error| ProviderError::Malformed(error.to_string()))?;
        let guard = self
            .reserve()
            .map_err(|error| ProviderError::Malformed(error.to_string()))?;
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        self.spawn_prepared(request, guard)
            .map_err(|error| ProviderError::Malformed(error.to_string()))
    }
}

fn now(clock: &dyn Clock) -> trogonai_harness_types::UnixMillis {
    trogonai_harness_types::UnixMillis::from_system_time(clock.now())
        .unwrap_or(trogonai_harness_types::UnixMillis::new(i64::MAX))
}

struct LiveStream {
    receiver: tokio::sync::mpsc::Receiver<Result<StreamEvent, ProviderError>>,
    completion: tokio::sync::oneshot::Receiver<Option<ProviderError>>,
    settled: bool,
    task: tokio::task::JoinHandle<()>,
}
impl futures_util::Stream for LiveStream {
    type Item = Result<StreamEvent, ProviderError>;
    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        match self.receiver.poll_recv(cx) {
            Poll::Ready(None) if !self.settled => match std::pin::Pin::new(&mut self.completion).poll(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(result) => {
                    self.settled = true;
                    Poll::Ready(match result {
                        Ok(Some(error)) => Some(Err(error)),
                        Ok(None) => None,
                        Err(_) => Some(Err(ProviderError::Cancelled)),
                    })
                }
            },
            result => result,
        }
    }
}
impl Drop for LiveStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct ActiveGuard(Arc<std::sync::atomic::AtomicUsize>);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

type PermitFuture = std::pin::Pin<
    Box<
        dyn Future<
                Output = Result<
                    tokio::sync::mpsc::OwnedPermit<Result<StreamEvent, ProviderError>>,
                    tokio::sync::mpsc::error::SendError<()>,
                >,
            > + Send,
    >,
>;

struct Forward {
    sender: tokio::sync::mpsc::Sender<Result<StreamEvent, ProviderError>>,
    reserve: Option<PermitFuture>,
    frames: usize,
    bytes: usize,
    limits: RoleLimits,
    grant: ProviderGrant,
    cancel: CancelToken,
    terminal: Arc<std::sync::atomic::AtomicBool>,
    finished: bool,
    accepted_error: Arc<std::sync::Mutex<Option<ProviderError>>>,
    done: Option<tokio::sync::oneshot::Sender<Result<(), ProviderError>>>,
}
impl Forward {
    fn fail(&mut self, error: ProviderError) -> std::task::Poll<wasmtime::Result<wasmtime::component::StreamResult>> {
        let mut accepted = self
            .accepted_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if accepted.is_none() {
            *accepted = Some(error);
        }
        std::task::Poll::Ready(Ok(wasmtime::component::StreamResult::Dropped))
    }
}
impl wasmtime::component::StreamConsumer<State> for Forward {
    type Item = Result<wit::StreamEvent, wit::ProviderError>;
    fn poll_consume(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        store: wasmtime::StoreContextMut<State>,
        mut source: wasmtime::component::Source<'_, Self::Item>,
        finish: bool,
    ) -> std::task::Poll<wasmtime::Result<wasmtime::component::StreamResult>> {
        if self.finished {
            return Poll::Ready(Ok(StreamResult::Dropped));
        }
        if self.cancel.is_cancelled() {
            return self.fail(ProviderError::Cancelled);
        }
        let this = &mut *self;
        let reserve = this
            .reserve
            .get_or_insert_with(|| Box::pin(this.sender.clone().reserve_owned()));
        let permit = match reserve.as_mut().poll(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Ok(permit)) => permit,
            Poll::Ready(Err(_)) => return Poll::Ready(Ok(StreamResult::Dropped)),
        };
        self.reserve = None;
        let mut item = None;
        source.read(store, &mut item)?;
        if let Some(item) = item {
            self.frames += 1;
            self.bytes = self.bytes.saturating_add(format!("{item:?}").len());
            if self.frames > self.limits.frames || self.bytes > self.limits.output_bytes {
                return self.fail(ProviderError::Malformed("provider output exceeds scope".to_owned()));
            }
            if let Err(error) = self
                .grant
                .lease
                .validate(self.grant.route, now(self.grant.clock.as_ref()))
            {
                return self.fail(ProviderError::Unauthorized(error.to_string()));
            }
            let event = match item.map_err(error_from_wit).and_then(native_event) {
                Ok(event) => event,
                Err(error) => return self.fail(error),
            };
            self.finished = matches!(&event, StreamEvent::Finished(_));
            if self.finished {
                self.terminal.store(true, std::sync::atomic::Ordering::Release);
            }
            permit.send(Ok(event));
            return Poll::Ready(Ok(if self.finished {
                StreamResult::Dropped
            } else {
                StreamResult::Completed
            }));
        }
        Poll::Ready(Ok(if finish {
            StreamResult::Dropped
        } else {
            StreamResult::Completed
        }))
    }
}
impl Drop for Forward {
    fn drop(&mut self) {
        if let Some(done) = self.done.take() {
            let result = if self.finished {
                Ok(())
            } else {
                Err(ProviderError::Malformed(
                    "provider stream ended without terminal outcome".to_owned(),
                ))
            };
            let _ = done.send(result);
        }
    }
}
fn native_event(event: wit::StreamEvent) -> Result<StreamEvent, ProviderError> {
    Ok(match event {
        wit::StreamEvent::Content(value) => StreamEvent::Content(value),
        wit::StreamEvent::Reasoning(value) => StreamEvent::Reasoning(value),
        wit::StreamEvent::ToolCallStarted(value) => StreamEvent::ToolCallStarted {
            id: trogonai_harness_types::ToolCallId::new(value.id)
                .map_err(|error| ProviderError::Malformed(error.to_string()))?,
            name: trogonai_harness_types::ToolName::new(value.name)
                .map_err(|error| ProviderError::Malformed(error.to_string()))?,
        },
        wit::StreamEvent::ToolArguments(value) => StreamEvent::ToolArguments {
            id: trogonai_harness_types::ToolCallId::new(value.id)
                .map_err(|error| ProviderError::Malformed(error.to_string()))?,
            chunk: value.chunk,
        },
        wit::StreamEvent::Finished(value) => StreamEvent::Finished(Box::new(
            completion_from_wit(value).map_err(|error| ProviderError::Malformed(error.to_string()))?,
        )),
    })
}

fn native_request(request: ProviderRequest) -> Result<RequestData, ProviderError> {
    let mut instructions = Vec::new();
    let mut messages = Vec::new();
    let mut images = trogonai_harness_contracts::provider::VerifiedImages::none();
    for (index, message) in request.messages.into_iter().enumerate() {
        if matches!(&message, trogonai_harness_types::Message::System { .. }) {
            if !request.images.for_message(index).is_empty() {
                return Err(ProviderError::BadRequest(
                    "provider instruction cannot carry user image bytes".to_owned(),
                ));
            }
            instructions.push(message);
        } else {
            let snapshots = request.images.for_message(index);
            if !snapshots.is_empty() {
                images.attach(messages.len(), snapshots.to_vec());
            }
            messages.push(message);
        }
    }
    Ok(RequestData {
        model: request.model,
        instructions,
        messages,
        tools: ToolSelection {
            advertised: request.tools,
            additional: vec![],
            selected_dynamic: request.selected_dynamic,
        },
        tool_choice: request.tool_choice,
        options: request.options,
        images,
    })
}
