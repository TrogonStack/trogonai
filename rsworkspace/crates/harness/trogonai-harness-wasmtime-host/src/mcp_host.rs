use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll};

use wasmtime::StoreContextMut;
use wasmtime::component::{Destination, Resource, StreamProducer, StreamResult};

use crate::HostState;
use crate::mcp_broker::{
    ChangeStream, McpBrokerHandle, OperationStream, OwnerOperationEvent, OwnerSelectedTool, PendingInputData,
};
use crate::mcp_client_component::trogonstack::trogonai_mcp::{client, types};
use crate::mcp_events::{OperationIdentity, RequestIdentity, ServerIdentity};

mod constants;
use constants::{
    MAX_MCP_BROKERS, MAX_MCP_OPERATION_STREAMS, MAX_MCP_PENDING_INPUTS, MAX_MCP_PENDING_METADATA_BYTES,
    MAX_MCP_SELECTED_METADATA_BYTES, MAX_MCP_SELECTED_TOOLS, MAX_MCP_SUBSCRIPTIONS,
};

static NEXT_OPERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub(crate) struct McpResources {
    next: u32,
    operation_streams: Arc<AtomicUsize>,
    subscriptions: Arc<AtomicUsize>,
    pub(crate) brokers: HashMap<u32, McpBrokerHandle>,
    pub(crate) selected: HashMap<u32, OwnerSelectedTool>,
    pub(crate) pending: HashMap<u32, PendingResource>,
}

pub(crate) struct PendingResource {
    pub data: PendingInputData,
    pub broker: McpBrokerHandle,
}

struct MetadataBudget {
    remaining: usize,
}

impl MetadataBudget {
    const fn new(bytes: usize) -> Self {
        Self { remaining: bytes }
    }

    fn charge(&mut self, bytes: usize) -> Result<(), client::BrokerError> {
        self.remaining = self.remaining.checked_sub(bytes).ok_or(client::BrokerError::Overflow)?;
        Ok(())
    }

    fn selected(&mut self, value: &OwnerSelectedTool) -> Result<(), client::BrokerError> {
        let info = &value.info;
        let definition = &info.definition;
        for capacity in [
            info.advertised_name.capacity(),
            info.server.value.capacity(),
            definition.name.capacity(),
            definition.description.capacity(),
            definition.input_schema_json.capacity(),
            info.definition_digest.capacity(),
        ] {
            self.charge(capacity)?;
        }
        for value in [
            definition.title.as_ref(),
            definition.output_schema_json.as_ref(),
            definition.icons_json.as_ref(),
            definition.annotations_json.as_ref(),
            definition.metadata_json.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            self.charge(value.capacity())?;
        }
        let payload = match &value.advertisement {
            client::Advertisement::Selected(payload) | client::Advertisement::Rejected(payload) => payload,
        };
        self.charge(payload.model_output.capacity())?;
        if let Some(value) = &payload.notice {
            self.charge(value.capacity())?;
        }
        Ok(())
    }

    fn pending(&mut self, value: &PendingInputData) -> Result<(), client::BrokerError> {
        self.charge(value.operation.server.retained_capacity_bytes())?;
        self.charge(
            value
                .requests
                .capacity()
                .checked_mul(std::mem::size_of::<types::ElicitationRequest>())
                .ok_or(client::BrokerError::Overflow)?,
        )?;
        for request in &value.requests {
            self.charge(request.id.capacity())?;
            self.charge(request.message.capacity())?;
            let payload = match &request.input {
                types::ElicitationInput::Form(value) | types::ElicitationInput::Url(value) => value,
            };
            self.charge(payload.capacity())?;
        }
        Ok(())
    }
}

pub(crate) struct StreamPermit(Arc<AtomicUsize>);

impl StreamPermit {
    fn acquire(counter: &Arc<AtomicUsize>, limit: usize) -> Result<Self, client::BrokerError> {
        let mut active = counter.load(Ordering::Acquire);
        loop {
            if active >= limit {
                return Err(client::BrokerError::Overflow);
            }
            match counter.compare_exchange_weak(active, active + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break,
                Err(current) => active = current,
            }
        }
        Ok(Self(Arc::clone(counter)))
    }
}

impl Drop for StreamPermit {
    fn drop(&mut self) {
        let previous = self.0.fetch_sub(1, Ordering::Release);
        debug_assert!(previous > 0);
    }
}

impl McpResources {
    pub(crate) fn operation_stream(&self) -> Result<StreamPermit, client::BrokerError> {
        StreamPermit::acquire(&self.operation_streams, MAX_MCP_OPERATION_STREAMS)
    }

    pub(crate) fn subscription(&self) -> Result<StreamPermit, client::BrokerError> {
        StreamPermit::acquire(&self.subscriptions, MAX_MCP_SUBSCRIPTIONS)
    }

    fn selected_metadata(&self, proposed: &[OwnerSelectedTool]) -> Result<(), client::BrokerError> {
        let mut budget = MetadataBudget::new(MAX_MCP_SELECTED_METADATA_BYTES);
        for value in self.selected.values().chain(proposed.iter()) {
            budget.selected(value)?;
        }
        Ok(())
    }

    fn pending_metadata(&self, proposed: &PendingInputData) -> Result<(), client::BrokerError> {
        let mut budget = MetadataBudget::new(MAX_MCP_PENDING_METADATA_BYTES);
        for value in self.pending.values() {
            budget.pending(&value.data)?;
        }
        budget.pending(proposed)
    }

    fn id(&mut self) -> Result<u32, client::BrokerError> {
        self.next = self.next.checked_add(1).ok_or(client::BrokerError::Unavailable)?;
        Ok(self.next)
    }
    pub(crate) fn broker(&mut self, value: McpBrokerHandle) -> Result<Resource<client::Broker>, client::BrokerError> {
        if self.brokers.len() >= MAX_MCP_BROKERS {
            return Err(client::BrokerError::Overflow);
        }
        let id = self.id()?;
        self.brokers.insert(id, value);
        Ok(Resource::new_own(id))
    }
    pub(crate) fn selected(
        &mut self,
        value: OwnerSelectedTool,
    ) -> Result<Resource<client::SelectedTool>, client::BrokerError> {
        if self.selected.len() >= MAX_MCP_SELECTED_TOOLS {
            return Err(client::BrokerError::Overflow);
        }
        self.selected_metadata(std::slice::from_ref(&value))?;
        let id = self.id()?;
        self.selected.insert(id, value);
        Ok(Resource::new_own(id))
    }
    pub(crate) fn selected_batch(
        &mut self,
        values: Vec<OwnerSelectedTool>,
    ) -> Result<Vec<Resource<client::SelectedTool>>, client::BrokerError> {
        if values.len() > MAX_MCP_SELECTED_TOOLS.saturating_sub(self.selected.len()) {
            return Err(client::BrokerError::Overflow);
        }
        self.selected_metadata(&values)?;
        let count = u32::try_from(values.len()).map_err(|_| client::BrokerError::Overflow)?;
        let end = self.next.checked_add(count).ok_or(client::BrokerError::Unavailable)?;
        let mut resources = Vec::with_capacity(values.len());
        for (previous, value) in (self.next..end).zip(values) {
            let id = previous + 1;
            self.selected.insert(id, value);
            resources.push(Resource::new_own(id));
        }
        self.next = end;
        Ok(resources)
    }
    pub(crate) fn pending(
        &mut self,
        value: PendingResource,
    ) -> Result<Resource<client::PendingInput>, client::BrokerError> {
        if self.pending.len() >= MAX_MCP_PENDING_INPUTS {
            return Err(client::BrokerError::Overflow);
        }
        self.pending_metadata(&value.data)?;
        let id = self.id()?;
        self.pending.insert(id, value);
        Ok(Resource::new_own(id))
    }
    pub(crate) fn drop_broker(&mut self, id: u32) {
        self.brokers.remove(&id);
    }
    pub(crate) fn drop_selected(&mut self, id: u32) {
        self.selected.remove(&id);
    }
    pub(crate) fn drop_pending(&mut self, id: u32) {
        self.pending.remove(&id);
    }
}

pub(crate) fn operation(server: &client::ServerId) -> OperationIdentity {
    OperationIdentity {
        server: ServerIdentity::new(server.value.clone()),
        request: RequestIdentity::new(NEXT_OPERATION.fetch_add(1, Ordering::Relaxed)),
    }
}

enum Step<T> {
    Item(T),
    End,
    Cancelled,
    Readiness,
}

pub(crate) struct OperationProducer {
    stream: Option<OperationStream>,
    broker: McpBrokerHandle,
    admission: Option<StreamPermit>,
    cancelled: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl OperationProducer {
    pub(crate) fn new(stream: OperationStream, broker: McpBrokerHandle, admission: StreamPermit) -> Self {
        let cancellation = stream.cancellation();
        Self {
            stream: Some(stream),
            broker,
            admission: Some(admission),
            cancelled: Box::pin(async move { cancellation.cancelled().await }),
        }
    }

    fn poll_step(
        &mut self,
        cx: &mut Context<'_>,
        capacity: usize,
        finish: bool,
    ) -> Poll<Step<Result<OwnerOperationEvent, client::BrokerError>>> {
        if finish {
            self.stream.take();
            self.admission.take();
            return Poll::Ready(Step::Cancelled);
        }
        if self.cancelled.as_mut().poll(cx).is_ready() {
            self.stream.take();
            self.admission.take();
            return Poll::Ready(Step::End);
        }
        if capacity == 0 {
            return Poll::Ready(Step::Readiness);
        }
        let polled = {
            let Some(stream) = &mut self.stream else {
                self.admission.take();
                return Poll::Ready(Step::End);
            };
            let future = stream.recv();
            tokio::pin!(future);
            match future.as_mut().poll(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(None) => Poll::Ready(Step::End),
                Poll::Ready(Some(event)) => Poll::Ready(Step::Item(event.value)),
            }
        };
        if matches!(polled, Poll::Ready(Step::End)) {
            self.stream.take();
            self.admission.take();
        }
        polled
    }
}

impl StreamProducer<HostState> for OperationProducer {
    type Item = Result<client::OperationEvent, client::BrokerError>;
    type Buffer = Option<Self::Item>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut store: StoreContextMut<'a, HostState>,
        mut destination: Destination<'a, Self::Item, Self::Buffer>,
        finish: bool,
    ) -> Poll<Result<StreamResult, wasmtime::Error>> {
        // `None` is a host reader, which takes whatever is written.
        let capacity = destination.remaining(&mut store)?.unwrap_or(1);
        match self.poll_step(cx, capacity, finish) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Step::End) => Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Ready(Step::Cancelled) => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Ready(Step::Readiness) => Poll::Ready(Ok(StreamResult::Completed)),
            Poll::Ready(Step::Item(event)) => {
                let value = match event {
                    Err(error) => Err(error),
                    Ok(OwnerOperationEvent::Progress(value)) => Ok(client::OperationEvent::Progress(value)),
                    Ok(OwnerOperationEvent::EngineRequest(handle)) => Ok(client::OperationEvent::EngineRequest(handle)),
                    Ok(OwnerOperationEvent::InputProgress(value)) => Ok(client::OperationEvent::InputProgress(value)),
                    Ok(OwnerOperationEvent::UrlCompletion) => {
                        Ok(client::OperationEvent::InputProgress(client::InputProgress {
                            id: "url".to_owned(),
                            phase: client::InputPhase::Completed,
                        }))
                    }
                    Ok(OwnerOperationEvent::Completed(value)) => Ok(client::OperationEvent::Completed(value)),
                    Ok(OwnerOperationEvent::InputRequired(data)) => {
                        match store.data_mut().mcp_resources.pending(PendingResource {
                            data,
                            broker: self.broker.clone(),
                        }) {
                            Ok(resource) => Ok(client::OperationEvent::InputRequired(resource)),
                            Err(error) => {
                                self.stream.take();
                                self.admission.take();
                                Err(error)
                            }
                        }
                    }
                };
                destination.set_buffer(Some(value));
                Poll::Ready(Ok(StreamResult::Completed))
            }
        }
    }
}

pub(crate) struct ChangeProducer {
    stream: Option<ChangeStream>,
    admission: Option<StreamPermit>,
    cancelled: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl ChangeProducer {
    pub(crate) fn new(stream: ChangeStream, admission: StreamPermit) -> Self {
        let cancellation = stream.cancellation();
        Self {
            stream: Some(stream),
            admission: Some(admission),
            cancelled: Box::pin(async move { cancellation.cancelled().await }),
        }
    }

    fn close(&mut self) {
        self.stream.take();
        self.admission.take();
    }
}

impl StreamProducer<HostState> for ChangeProducer {
    type Item = Result<client::ChangeEvent, client::BrokerError>;
    type Buffer = Option<Self::Item>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut store: StoreContextMut<'a, HostState>,
        mut destination: Destination<'a, Self::Item, Self::Buffer>,
        finish: bool,
    ) -> Poll<Result<StreamResult, wasmtime::Error>> {
        if finish {
            self.close();
            return Poll::Ready(Ok(StreamResult::Cancelled));
        }
        if self.cancelled.as_mut().poll(cx).is_ready() {
            self.close();
            return Poll::Ready(Ok(StreamResult::Dropped));
        }
        if destination.remaining(&mut store)? == Some(0) {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        let polled = {
            let Some(stream) = &mut self.stream else {
                self.admission.take();
                return Poll::Ready(Ok(StreamResult::Dropped));
            };
            let future = stream.recv();
            tokio::pin!(future);
            match future.as_mut().poll(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(None) => Poll::Ready(Ok(StreamResult::Dropped)),
                Poll::Ready(Some(event)) => {
                    let value = event.value.map(|change| client::ChangeEvent {
                        server: change.server,
                        sequence: event.sequence.get(),
                        connection_generation: change.connection_generation,
                        catalog_generation: change.catalog_generation,
                        auth_generation: change.auth_generation,
                        value: change.value,
                    });
                    destination.set_buffer(Some(value));
                    Poll::Ready(Ok(StreamResult::Completed))
                }
            }
        };
        if matches!(polled, Poll::Ready(Ok(StreamResult::Dropped))) {
            self.close();
        }
        polled
    }
}

pub(crate) fn broker(
    state: &mut HostState,
    resource: Resource<client::Broker>,
) -> Result<McpBrokerHandle, client::BrokerError> {
    state
        .mcp_resources
        .brokers
        .get(&resource.rep())
        .cloned()
        .ok_or(client::BrokerError::Conflict)
}

pub(crate) fn selected(
    state: &mut HostState,
    resource: Resource<client::SelectedTool>,
) -> Result<(crate::mcp_broker::SelectionId, client::ServerId, McpBrokerHandle), client::BrokerError> {
    let selected = state
        .mcp_resources
        .selected
        .get(&resource.rep())
        .ok_or(client::BrokerError::Conflict)?;
    let id = selected.id;
    let server = selected.info.server.clone();
    let broker = state.mcp.clone().ok_or(client::BrokerError::Unavailable)?;
    Ok((id, server, broker))
}

#[cfg(test)]
mod admission_tests;

#[cfg(test)]
mod stream_admission_tests;
