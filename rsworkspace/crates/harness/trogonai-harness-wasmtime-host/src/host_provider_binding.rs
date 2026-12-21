#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::future::Future;
use std::sync::Arc;

use trogonai_harness_types::{ContentHash, HostProviderBinding};
use wasmtime::component::{Accessor, HasSelf, Linker, StreamReader};

use crate::durable_bound_embed::trogonstack::trogonai_provider::host_provider_binding as binding;
use crate::host_provider_adapter::NativeEventProducer;
use crate::host_provider_service::{BoundProviderContext, ProviderBindingError, provider_request};
use crate::provider_component::trogonstack::trogonai_provider::types as wit;
use crate::provider_conversion::{ProviderConversionError, error_to_wit, request_from_wit};
use crate::{HostProviderService, HostState};

type HostData = HasSelf<HostState>;
type WireBinding = (u64, u64, u64, u64);

impl binding::Host for HostState {}

fn current_service(
    accessor: &Accessor<HostState, HostData>,
) -> (Option<Arc<HostProviderService>>, BoundProviderContext) {
    accessor.with(|mut access| {
        let state = access.get();
        (
            state.provider.clone(),
            BoundProviderContext::new(state.store_scope.clone(), state.policy.clone()),
        )
    })
}

fn encode(value: HostProviderBinding) -> WireBinding {
    let digest = value.digest();
    let chunks = digest.as_bytes().as_chunks::<8>().0;
    (
        u64::from_le_bytes(chunks[0]),
        u64::from_le_bytes(chunks[1]),
        u64::from_le_bytes(chunks[2]),
        u64::from_le_bytes(chunks[3]),
    )
}

fn decode(value: WireBinding) -> HostProviderBinding {
    let mut bytes = [0; 32];
    for (chunk, word) in bytes
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip([value.0, value.1, value.2, value.3])
    {
        chunk.copy_from_slice(&word.to_le_bytes());
    }
    HostProviderBinding::new(ContentHash::from_bytes(bytes))
}

#[derive(Debug, thiserror::Error)]
enum ImportRefusalError {
    #[error("host provider is unavailable")]
    Unavailable,
    #[error(transparent)]
    Service(#[from] ProviderBindingError),
    #[error("host provider has no durable binding")]
    MissingBinding,
    #[error("expected provider binding does not match current host registration")]
    BindingMismatch,
    #[error(transparent)]
    Conversion(#[from] ProviderConversionError),
}

fn wire_error(error: ImportRefusalError) -> wit::ProviderError {
    match error {
        ImportRefusalError::Conversion(error) => wit::ProviderError::Malformed(error.to_string()),
        ImportRefusalError::Service(ProviderBindingError::Provider(error)) => error_to_wit(error),
        error => wit::ProviderError::Unauthorized(error.to_string()),
    }
}

async fn bound_producer(
    service: Arc<HostProviderService>,
    context: BoundProviderContext,
    expected: HostProviderBinding,
    request: wit::TurnRequest,
) -> Result<NativeEventProducer, ImportRefusalError> {
    let current = service
        .current_binding(&context)?
        .ok_or(ImportRefusalError::MissingBinding)?;
    if current != expected {
        return Err(ImportRefusalError::BindingMismatch);
    }
    let request = provider_request(request_from_wit(request)?);
    let stream = service.stream_bound(&context, expected, request).await?;
    Ok(NativeEventProducer::new(stream))
}

impl binding::HostWithStore<HostState> for HostData {
    fn current_binding(
        accessor: &Accessor<HostState, Self>,
    ) -> impl Future<Output = Result<Option<WireBinding>, wit::ProviderError>> + Send {
        let (service, context) = current_service(accessor);
        async move {
            let service = service.ok_or_else(|| wire_error(ImportRefusalError::Unavailable))?;
            service
                .current_binding(&context)
                .map(|value| value.map(encode))
                .map_err(|error| wire_error(error.into()))
        }
    }

    fn stream_bound(
        accessor: &Accessor<HostState, Self>,
        expected_binding: WireBinding,
        request: wit::TurnRequest,
    ) -> impl Future<Output = Result<StreamReader<Result<wit::StreamEvent, wit::ProviderError>>, wit::ProviderError>> + Send
    {
        let (service, context) = current_service(accessor);
        async move {
            let service = service.ok_or_else(|| wire_error(ImportRefusalError::Unavailable))?;
            let producer = bound_producer(service, context, decode(expected_binding), request)
                .await
                .map_err(wire_error)?;
            accessor.with(|mut access| {
                StreamReader::new(&mut access, producer)
                    .map_err(|error| wit::ProviderError::Malformed(error.to_string()))
            })
        }
    }
}

pub(crate) fn add_to_linker(linker: &mut Linker<HostState>) -> wasmtime::Result<()> {
    binding::add_to_linker::<_, HostData>(linker, |state| state)
}
