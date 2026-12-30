//! Share a single authorized history between native validation and the Wasm decision.
//! Only the guest's matching, guarded append reaches the backing store.
use std::collections::BTreeSet;

use futures::future::BoxFuture;
use sha2::{Digest, Sha256};
use trogon_decider_runtime::{
    AppendStreamRequest, AppendStreamResponse, ReadFrom, ReadStreamRequest, ReadStreamResponse, StreamAppend,
    StreamRead, WritePrecondition,
};
use trogon_decider_wasm_runtime::{
    WasmCommandError, WasmCommandExecution, WasmDeciderEngine, WasmDeciderModule, WasmEngineConfig,
};
use trogonai_proto::scheduler::schedules::{
    CREATE_SCHEDULE_TYPE_URL, PAUSE_SCHEDULE_TYPE_URL, REMOVE_SCHEDULE_TYPE_URL, RESUME_SCHEDULE_TYPE_URL,
};

use super::{CommandHistory, HistoryError, ScheduleId};

#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    #[error("scheduler component digest mismatch")]
    Digest,
    #[error("cannot load scheduler component")]
    Load,
    #[error("unexpected scheduler component descriptor")]
    Descriptor,
}

pub struct RoutedDecider {
    module: WasmDeciderModule,
    digest: String,
    current: Box<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>,
}

impl RoutedDecider {
    /// Compile once before accepting commands. The host must obtain the digest and
    /// check current authorization from its own trusted deployment configuration.
    pub fn load<F, Fut>(bytes: &[u8], expected: &str, current: F) -> Result<Self, RouteError>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        let digest = hex::encode(Sha256::digest(bytes));
        if digest != expected {
            return Err(RouteError::Digest);
        }
        let engine = WasmDeciderEngine::new(WasmEngineConfig::default()).map_err(|_| RouteError::Load)?;
        let module = WasmDeciderModule::load(engine, bytes).map_err(|_| RouteError::Load)?;
        let required = BTreeSet::from([
            CREATE_SCHEDULE_TYPE_URL,
            PAUSE_SCHEDULE_TYPE_URL,
            RESUME_SCHEDULE_TYPE_URL,
            REMOVE_SCHEDULE_TYPE_URL,
        ]);
        if module.name().as_str() != "scheduler.schedules"
            || module
                .command_types()
                .map(|name| name.as_str())
                .collect::<BTreeSet<_>>()
                != required
            || module.commands().iter().any(|spec| {
                spec.write_precondition()
                    != if spec.command_type().as_str() == CREATE_SCHEDULE_TYPE_URL {
                        WritePrecondition::NoStream
                    } else {
                        WritePrecondition::StreamUnchanged
                    }
            })
        {
            return Err(RouteError::Descriptor);
        }
        Ok(Self {
            module,
            digest,
            current: Box::new(move || Box::pin(current())),
        })
    }

    pub(in crate::command_host) async fn check(&self) -> Result<(), HistoryError> {
        (self.current)().await.then_some(()).ok_or(HistoryError::Unavailable)
    }

    pub(in crate::command_host) fn digest(&self) -> &str {
        &self.digest
    }
}

struct Guest<'a> {
    history: &'a CommandHistory<'a>,
    route: &'a RoutedDecider,
    expected: Option<AppendStreamRequest<'a, ScheduleId>>,
}

impl StreamRead<str> for Guest<'_> {
    type Error = HistoryError;

    async fn read_stream(&self, request: ReadStreamRequest<'_, str>) -> Result<ReadStreamResponse, HistoryError> {
        if request.stream_id != self.history.id.storage_key() || request.from != ReadFrom::Beginning {
            return Err(HistoryError::Mismatch);
        }
        self.history.replay.get().cloned().ok_or(HistoryError::Mismatch)
    }
}

impl StreamAppend<str> for Guest<'_> {
    type Error = HistoryError;

    async fn append_stream(&self, request: AppendStreamRequest<'_, str>) -> Result<AppendStreamResponse, HistoryError> {
        let expected = self.expected.as_ref().ok_or(HistoryError::Mismatch)?;
        if request.stream_id != self.history.id.storage_key()
            || expected.stream_id != self.history.id
            || request.stream_write_precondition != expected.stream_write_precondition
            || request.events != expected.events
        {
            return Err(HistoryError::Mismatch);
        }
        self.route.check().await?;
        self.history
            .commit(AppendStreamRequest {
                stream_id: self.history.id,
                stream_write_precondition: request.stream_write_precondition,
                events: request.events,
            })
            .await
    }
}

impl CommandHistory<'_> {
    pub(super) async fn guest_append(
        &self,
        route: &RoutedDecider,
        expected: AppendStreamRequest<'_, ScheduleId>,
    ) -> Result<AppendStreamResponse, HistoryError> {
        let [event] = expected.events.as_slice() else {
            return Err(HistoryError::Mismatch);
        };
        let headers = event.headers.clone();
        let guest = Guest {
            history: self,
            route,
            expected: Some(expected),
        };
        match WasmCommandExecution::new(&route.module, &guest, self.input.command())
            .with_expected_revision(self.input.expected_revision())
            .with_command_id(self.command_id)
            .with_headers(headers)
            .execute()
            .await
        {
            Ok(outcome) => Ok(AppendStreamResponse {
                stream_position: outcome.stream_position(),
            }),
            Err(WasmCommandError::Append(error) | WasmCommandError::ReadStream(error)) => Err(error),
            Err(_) => Err(HistoryError::Mismatch),
        }
    }

    pub(in crate::command_host) async fn check_rejection(&self, code: &str, message: &str) -> Result<(), HistoryError> {
        let Some(route) = self.route else { return Ok(()) };
        let guest = Guest {
            history: self,
            route,
            expected: None,
        };
        match WasmCommandExecution::new(&route.module, &guest, self.input.command())
            .with_expected_revision(self.input.expected_revision())
            .execute()
            .await
        {
            Err(WasmCommandError::Rejected(error)) if error.code == code && error.message == message => {
                route.check().await
            }
            _ => Err(HistoryError::Mismatch),
        }
    }
}
