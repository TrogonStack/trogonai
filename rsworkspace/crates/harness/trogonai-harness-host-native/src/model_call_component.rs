//! A per-model-call policy served by a `model-call-plugin` WebAssembly
//! component.
//!
//! The component's world imports only its package's types, and this host
//! links nothing else, so a plugin has no clock, randomness, filesystem,
//! network or credential. Every invocation runs in a fresh instance under a
//! fixed instruction and memory budget, on one worker thread that takes
//! invocations in order.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use futures_channel::{mpsc, oneshot};
use futures_util::StreamExt;
use trogonai_harness_host::model_call_plugin::{
    AfterCall, BeforeCall, CallDecision, CallIndex, ExcerptRole, ModelCallConnector, ModelCallPluginError,
    checked_notice,
};
use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{Engine, Store, StoreLimits, StoreLimitsBuilder};

use crate::bounded::Requests;
use crate::embedded_component::component_engine_config;

#[allow(missing_docs)]
mod bindings;
mod constants;
#[cfg(test)]
mod tests;

use bindings::trogonstack::trogonai_model_call::types as wit;
use bindings::{ModelCallPlugin, ModelCallPluginPre};
use constants::{COMPONENT_BYTES, FUEL, HOSTCALL_FUEL, MEMORY_BYTES, TYPES_IMPORT};

/// Why a model-call component could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum ModelCallLoadError {
    /// The component file could not be read.
    #[error("could not read the model-call component at {path}: {source}")]
    Read {
        /// Where it was looked for.
        path: String,
        /// What reading it said.
        source: std::io::Error,
    },
    /// The component is larger than the loader reads.
    #[error("the model-call component is larger than {COMPONENT_BYTES} bytes")]
    TooLarge,
    /// The bytes are not a binary WebAssembly component.
    #[error("the model-call component is not binary WebAssembly")]
    NotBinary,
    /// The component asks for a capability this host does not offer.
    #[error("the model-call component imports {0}, which a model-call plugin may not")]
    Import(String),
    /// The component does not compile or does not match the plugin world.
    #[error("could not prepare the model-call component: {0}")]
    Component(String),
    /// The engine or its worker thread could not be started.
    #[error("could not start the model-call component: {0}")]
    Engine(String),
}

/// A loaded model-call plugin component.
#[derive(Clone)]
pub struct ModelCallComponent {
    requests: Arc<Requests<Request>>,
}

impl std::fmt::Debug for ModelCallComponent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("ModelCallComponent").finish_non_exhaustive()
    }
}

impl ModelCallComponent {
    /// Loads the component at `path`.
    ///
    /// # Errors
    /// Returns [`ModelCallLoadError`] when the file cannot be read or the
    /// component is refused.
    pub fn from_file(path: &Path) -> Result<Self, ModelCallLoadError> {
        let unreadable = |source| ModelCallLoadError::Read {
            path: path.display().to_string(),
            source,
        };
        if !std::fs::metadata(path).map_err(unreadable)?.is_file() {
            return Err(unreadable(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "not a regular file",
            )));
        }
        let file = std::fs::File::open(path).map_err(unreadable)?;
        let mut bytes = Vec::new();
        file.take(u64::try_from(COMPONENT_BYTES).unwrap_or(u64::MAX).saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(unreadable)?;
        Self::from_bytes(&bytes)
    }

    /// Loads the component in `bytes`, compiling it before this returns.
    ///
    /// # Errors
    /// Returns [`ModelCallLoadError`] when the bytes are too large, are not
    /// binary WebAssembly, import anything but the package's types, or do not
    /// match the `model-call-plugin` world.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ModelCallLoadError> {
        if bytes.len() > COMPONENT_BYTES {
            return Err(ModelCallLoadError::TooLarge);
        }
        if !bytes.starts_with(b"\0asm") {
            return Err(ModelCallLoadError::NotBinary);
        }
        let mut config = component_engine_config();
        config
            .epoch_interruption(false)
            .consume_fuel(true)
            .cranelift_nan_canonicalization(true);
        let engine = Engine::new(&config).map_err(|error| ModelCallLoadError::Engine(error.to_string()))?;
        let component =
            Component::from_binary(&engine, bytes).map_err(|error| ModelCallLoadError::Component(error.to_string()))?;
        if let Some((name, _)) = component
            .component_type()
            .imports(&engine)
            .find(|(name, _)| *name != TYPES_IMPORT)
        {
            return Err(ModelCallLoadError::Import(name.to_owned()));
        }
        let mut linker = Linker::<GuestState>::new(&engine);
        wit::add_to_linker::<GuestState, HasSelf<GuestState>>(&mut linker, |state| state)
            .map_err(|error| ModelCallLoadError::Engine(error.to_string()))?;
        let prepared = linker
            .instantiate_pre(&component)
            .and_then(ModelCallPluginPre::new)
            .map_err(|error| ModelCallLoadError::Component(error.to_string()))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .map_err(|error| ModelCallLoadError::Engine(error.to_string()))?;
        let (requests, receiver) = Requests::new();
        std::thread::Builder::new()
            .name("trogonai-model-call".to_owned())
            .spawn(move || runtime.block_on(serve(&engine, &prepared, receiver)))
            .map_err(|error| ModelCallLoadError::Engine(error.to_string()))?;
        Ok(Self {
            requests: Arc::new(requests),
        })
    }

    fn offer(&self, request: Request) -> Result<(), ModelCallPluginError> {
        if self.requests.offer(request) {
            Ok(())
        } else {
            Err(ModelCallPluginError::Unavailable)
        }
    }
}

#[async_trait(?Send)]
impl ModelCallConnector for ModelCallComponent {
    async fn before_call(&self, input: BeforeCall) -> Result<CallDecision, ModelCallPluginError> {
        input.check()?;
        let input = before_input(input);
        let (answer, receiver) = oneshot::channel();
        self.offer(Request::Before(input, answer))?;
        let decision = receiver.await.map_err(|_| ModelCallPluginError::Unavailable)??;
        match decision {
            wit::CallDecision::Keep => CallDecision::Keep,
            wit::CallDecision::Abort => CallDecision::Abort,
            wit::CallDecision::Append(text) => CallDecision::Append(text),
        }
        .checked()
    }

    async fn after_call(&self, input: AfterCall) -> Result<Option<String>, ModelCallPluginError> {
        let input = wit::AfterCallInput {
            call: call_index(input.call),
            model: input.model.into_string(),
            usage: wit::Usage {
                input_tokens: input.usage.input_tokens,
                output_tokens: input.usage.output_tokens,
            },
            replaced: input.replaced,
            reply_tool_calls: input.reply_tool_calls,
        };
        let (answer, receiver) = oneshot::channel();
        self.offer(Request::After(input, answer))?;
        checked_notice(receiver.await.map_err(|_| ModelCallPluginError::Unavailable)??)
    }
}

enum Request {
    Before(
        wit::BeforeCallInput,
        oneshot::Sender<Result<wit::CallDecision, ModelCallPluginError>>,
    ),
    After(
        wit::AfterCallInput,
        oneshot::Sender<Result<Option<String>, ModelCallPluginError>>,
    ),
}

struct GuestState {
    limits: StoreLimits,
}

impl wit::Host for GuestState {}

async fn serve(engine: &Engine, prepared: &ModelCallPluginPre<GuestState>, mut requests: mpsc::Receiver<Request>) {
    while let Some(request) = requests.next().await {
        match request {
            Request::Before(input, answer) if !answer.is_canceled() => {
                let _ = answer.send(run_before(engine, prepared, input).await);
            }
            Request::After(input, answer) if !answer.is_canceled() => {
                let _ = answer.send(run_after(engine, prepared, input).await);
            }
            Request::Before(..) | Request::After(..) => {}
        }
    }
}

async fn instantiate(
    engine: &Engine,
    prepared: &ModelCallPluginPre<GuestState>,
) -> Result<(Store<GuestState>, ModelCallPlugin), ModelCallPluginError> {
    let mut store = Store::new(
        engine,
        GuestState {
            limits: StoreLimitsBuilder::new()
                .memory_size(MEMORY_BYTES)
                .table_elements(1 << 14)
                .instances(8)
                .tables(8)
                .memories(2)
                .build(),
        },
    );
    store.limiter(|state| &mut state.limits);
    store.set_fuel(FUEL).map_err(guest_error)?;
    store.set_hostcall_fuel(HOSTCALL_FUEL);
    let guest = prepared.instantiate_async(&mut store).await.map_err(guest_error)?;
    Ok((store, guest))
}

async fn run_before(
    engine: &Engine,
    prepared: &ModelCallPluginPre<GuestState>,
    input: wit::BeforeCallInput,
) -> Result<wit::CallDecision, ModelCallPluginError> {
    let (mut store, guest) = instantiate(engine, prepared).await?;
    store
        .run_concurrent(async |accessor| {
            guest
                .trogonstack_trogonai_model_call_plugin()
                .call_before_call(accessor, input)
                .await
        })
        .await
        .and_then(|called| called)
        .map_err(guest_error)
}

async fn run_after(
    engine: &Engine,
    prepared: &ModelCallPluginPre<GuestState>,
    input: wit::AfterCallInput,
) -> Result<Option<String>, ModelCallPluginError> {
    let (mut store, guest) = instantiate(engine, prepared).await?;
    store
        .run_concurrent(async |accessor| {
            guest
                .trogonstack_trogonai_model_call_plugin()
                .call_after_call(accessor, input)
                .await
        })
        .await
        .and_then(|called| called)
        .map_err(guest_error)
}

fn guest_error(error: wasmtime::Error) -> ModelCallPluginError {
    ModelCallPluginError::Failed(error.root_cause().to_string())
}

const fn call_index(index: CallIndex) -> wit::CallIndex {
    wit::CallIndex {
        turn: index.turn,
        step: index.step.get(),
        call: index.call,
        attempt: index.attempt,
    }
}

fn before_input(input: BeforeCall) -> wit::BeforeCallInput {
    let excerpts = input
        .excerpts
        .into_iter()
        .map(|excerpt| wit::Excerpt {
            role: match excerpt.role {
                ExcerptRole::User => wit::ExcerptRole::User,
                ExcerptRole::Assistant => wit::ExcerptRole::Assistant,
                ExcerptRole::ToolResult => wit::ExcerptRole::ToolResult,
            },
            text: excerpt.text,
        })
        .collect();
    let shape = input.shape;
    wit::BeforeCallInput {
        call: call_index(input.call),
        shape: wit::ConversationShape {
            messages: shape.messages,
            user_messages: shape.user_messages,
            assistant_messages: shape.assistant_messages,
            tool_results: shape.tool_results,
            tool_calls: shape.tool_calls,
            text_bytes: shape.text_bytes,
        },
        excerpts,
    }
}
