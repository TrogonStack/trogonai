use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use durable_nats_sdk::codec;
use durable_nats_sdk::context::Context;
use durable_nats_sdk::durable::{is_suspension, ChildIdentity, ParamHeaders};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::recorded::{EpochMillis, UnitInterval, FLUSH_FUNCTION};
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::{RegistrationOptions, Registry};
use wasmtime::{Caller, Extern, Linker, Memory, Module, Store, Trap};

use crate::batch::{Batch, BatchEntry};
use crate::capture::{Wait, WAIT_HEADER};
use crate::child::{rejection_text, result_text, FunctionName, JsonArgs, PromiseId};
use crate::http::{
    Body, HttpClient, HttpError, HttpMethod, HttpOutcome, HttpRequest, HttpUrl, ReqwestClient,
    HTTP_FUNCTION,
};
use crate::limits::{Fuel, Governor, Limits};
use crate::module::{ModuleCache, ModuleHash, MODULE_TAG};
use crate::policy::{ByteLimit, HttpPolicy};
use crate::replay::Playback;
use crate::WasmError;

const IMPORT_MODULE: &str = "durable";
const FAILED: i32 = -1;
pub(crate) const JOURNAL_TAG: &str = "workflow:wasm-journal";
const CALL_HEADER: &str = "workflow:wasm-call";
const EXTERNAL_WAIT: &str = "wasm-worker:external";
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq)]
pub enum HostValue {
    Now(i64),
    Random(f64),
    Call {
        function: String,
        result: i64,
    },
    TryCall {
        function: String,
        result: std::result::Result<i64, String>,
    },
    Slept(i64),
    Version {
        change_id: String,
        version: u32,
    },
    Http {
        status: Option<u16>,
    },
    Rpc {
        function: FunctionName,
        outcome: std::result::Result<String, String>,
    },
    Detached {
        function: FunctionName,
        handle: PromiseId,
    },
    Awaited {
        handle: PromiseId,
        outcome: std::result::Result<String, String>,
    },
    External {
        id: PromiseId,
        outcome: std::result::Result<String, String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Execution {
    pub output: i64,
    pub trace: Vec<HostValue>,
    pub tail: Batch,
    pub fuel_used: Fuel,
}

#[derive(Debug, Clone, Copy)]
enum FineKind {
    Now,
    Random,
}

impl FineKind {
    fn produce(self) -> BatchEntry {
        match self {
            Self::Now => BatchEntry::Now(EpochMillis::now()),
            Self::Random => BatchEntry::Random(UnitInterval::sample()),
        }
    }

    fn matches(self, entry: &BatchEntry) -> bool {
        matches!(
            (self, entry),
            (Self::Now, BatchEntry::Now(_)) | (Self::Random, BatchEntry::Random(_))
        )
    }

    fn identity(self) -> ChildIdentity {
        use durable_nats_sdk::recorded::{NOW_FUNCTION, RANDOM_FUNCTION};
        ChildIdentity::Function(
            match self {
                Self::Now => NOW_FUNCTION,
                Self::Random => RANDOM_FUNCTION,
            }
            .to_owned(),
        )
    }
}

#[derive(Default)]
struct Pending {
    buffer: Batch,
    consumed: usize,
}

impl Pending {
    fn reset(&mut self) {
        self.buffer = Batch::default();
        self.consumed = 0;
    }
}

struct HostState {
    ctx: Context,
    transport: Arc<Transport>,
    limits: Limits,
    request_cap: ByteLimit,
    governor: Governor,
    pending: Pending,
    marked: bool,
    playback: Option<Arc<Playback>>,
    outcome: Vec<u8>,
    trace: Vec<HostValue>,
    failure: Option<ClientError>,
}

impl HostState {
    fn fail(&mut self, error: ClientError) -> wasmtime::Error {
        self.failure = Some(error);
        wasmtime::Error::msg("host call failed")
    }
}

#[derive(Clone)]
pub struct WasmWorker {
    cache: ModuleCache,
    module: Module,
    hash: ModuleHash,
    transport: Arc<Transport>,
    limits: Limits,
    http: Arc<dyn HttpClient>,
    http_policy: HttpPolicy,
}

impl WasmWorker {
    pub fn new(wasm: &[u8], transport: Arc<Transport>) -> std::result::Result<Self, WasmError> {
        Self::with_cache(wasm, transport, &ModuleCache::new()?)
    }

    pub fn with_cache(
        wasm: &[u8],
        transport: Arc<Transport>,
        cache: &ModuleCache,
    ) -> std::result::Result<Self, WasmError> {
        let (hash, module) = cache.load(wasm)?;
        let policy = HttpPolicy::default();
        Ok(Self {
            cache: cache.clone(),
            module,
            hash,
            transport,
            limits: Limits::default(),
            http: Arc::new(ReqwestClient::new(HTTP_TIMEOUT, policy.clone())),
            http_policy: policy,
        })
    }

    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn http_policy(mut self, policy: HttpPolicy) -> Self {
        self.http = Arc::new(ReqwestClient::new(HTTP_TIMEOUT, policy.clone()));
        self.http_policy = policy;
        self
    }

    pub fn http_client(mut self, client: Arc<dyn HttpClient>) -> Self {
        self.http = client;
        self
    }

    pub fn module_hash(&self) -> &ModuleHash {
        &self.hash
    }

    pub async fn start(&self, run_id: &str, function: &str, input: i64) -> Result<()> {
        PromiseClient::new(self.transport.clone())
            .create(
                CreateOptions::new(run_id, i64::MAX)
                    .param(codec::encode(&vec![input])?)
                    .tag("workflow:target", "nats://workers.wasm")
                    .tag("workflow:fn", function)
                    .tag(MODULE_TAG, self.hash.as_str())
                    .tag(JOURNAL_TAG, "1"),
            )
            .await?;
        Ok(())
    }

    pub fn register_effects(&self, registry: &mut Registry) {
        let client = self.http.clone();
        registry.register_with_options(
            HTTP_FUNCTION,
            move |_, args| {
                let client = client.clone();
                async move {
                    let request: HttpRequest = args
                        .first()
                        .map(codec::decode)
                        .transpose()?
                        .flatten()
                        .ok_or_else(|| ClientError::Rejected("http call has no request".into()))?;
                    let outcome = match client.send(&request).await {
                        Ok(response) => HttpOutcome::Response(response),
                        Err(HttpError::Failed(message)) => HttpOutcome::Failure { message },
                        Err(HttpError::Denied(reason)) => HttpOutcome::Denied { reason },
                    };
                    codec::encode(&outcome)
                }
            },
            RegistrationOptions::new().not_idempotent(),
        );
    }

    pub fn registry(&self, function: &str) -> Registry {
        let mut registry = Registry::new();
        self.register_effects(&mut registry);
        let worker = self.clone();
        registry.register(function, move |ctx, args| {
            let worker = worker.clone();
            async move {
                let execution = worker.execute(ctx, args).await?;
                let value = codec::encode(&execution.output)?;
                Ok(execution.tail.headers()?.apply(value))
            }
        });
        registry
    }

    pub async fn execute(&self, ctx: Context, args: Vec<Value>) -> Result<Execution> {
        let marked = self.check_pin(ctx.corr_id()).await?;
        Guest {
            cache: &self.cache,
            module: &self.module,
            limits: self.limits,
            request_cap: self.http_policy.request_limit(),
            transport: self.transport.clone(),
            marked,
            playback: None,
        }
        .execute(ctx, args)
        .await
    }

    async fn check_pin(&self, run_id: &str) -> Result<bool> {
        let root = PromiseClient::new(self.transport.clone())
            .get(run_id)
            .await
            .map_err(|e| ClientError::Transient(format!("module pin read for {run_id}: {e}")))?;
        match root.tags.get(MODULE_TAG) {
            Some(pinned) if pinned != self.hash.as_str() => Err(WasmError::ModuleMismatch {
                run_id: run_id.to_owned(),
                pinned: ModuleHash::parse(pinned),
                held: self.hash.clone(),
            }
            .into()),
            _ => match root.tags.get(JOURNAL_TAG).map(String::as_str) {
                Some("1") => Ok(true),
                None => Ok(false),
                _ => Err(ClientError::Transient(
                    "unknown Wasm journal version".into(),
                )),
            },
        }
    }
}

pub(crate) struct Guest<'a> {
    pub cache: &'a ModuleCache,
    pub module: &'a Module,
    pub limits: Limits,
    pub request_cap: ByteLimit,
    pub transport: Arc<Transport>,
    pub marked: bool,
    pub playback: Option<Arc<Playback>>,
}

impl Guest<'_> {
    pub async fn execute(&self, ctx: Context, args: Vec<Value>) -> Result<Execution> {
        let input = first_i64(&args)?;

        let linker = self.linker()?;
        let mut store = Store::new(
            self.cache.engine(),
            HostState {
                ctx,
                transport: self.transport.clone(),
                limits: self.limits,
                request_cap: self.request_cap,
                governor: Governor::new(self.limits.memory),
                pending: Pending::default(),
                marked: self.marked,
                playback: self.playback.clone(),
                outcome: Vec::new(),
                trace: Vec::new(),
                failure: None,
            },
        );
        store.limiter(|state| &mut state.governor);
        store
            .set_fuel(self.limits.fuel.get())
            .map_err(|e| WasmError::Instantiate(e.to_string()))?;

        let instance = match linker.instantiate_async(&mut store, self.module).await {
            Ok(instance) => instance,
            Err(e) => return Err(classify(&mut store, e, self.limits, true)),
        };
        let run = instance
            .get_typed_func::<i64, i64>(&mut store, "run")
            .map_err(|e| WasmError::Instantiate(e.to_string()))?;

        match run.call_async(&mut store, input).await {
            Ok(output) => {
                let remaining = store.get_fuel().unwrap_or(0);
                let state = store.data_mut();
                if let Some(playback) = &state.playback {
                    playback.finish(&state.ctx, state.pending.consumed).await?;
                }
                Ok(Execution {
                    output,
                    trace: std::mem::take(&mut state.trace),
                    tail: std::mem::take(&mut state.pending.buffer),
                    fuel_used: Fuel::new(self.limits.fuel.get().saturating_sub(remaining)),
                })
            }
            Err(trap) => Err(classify(&mut store, trap, self.limits, false)),
        }
    }

    fn linker(&self) -> Result<Linker<HostState>> {
        let mut linker = Linker::new(self.cache.engine());
        let wrap = |e: wasmtime::Error| ClientError::from(WasmError::Instantiate(e.to_string()));

        linker
            .func_wrap_async(
                IMPORT_MODULE,
                "now",
                |mut caller: Caller<'_, HostState>, (): ()| {
                    Box::new(async move {
                        let result = fine(caller.data_mut(), FineKind::Now).await;
                        settle(
                            &mut caller,
                            result.map(|entry| match entry {
                                BatchEntry::Now(now) => now.as_i64(),
                                BatchEntry::Random(_) => unreachable!("kind was checked"),
                            }),
                        )
                        .inspect(|millis| caller.data_mut().trace.push(HostValue::Now(*millis)))
                    })
                },
            )
            .map_err(wrap)?;

        linker
            .func_wrap_async(
                IMPORT_MODULE,
                "random",
                |mut caller: Caller<'_, HostState>, (): ()| {
                    Box::new(async move {
                        let result = fine(caller.data_mut(), FineKind::Random).await;
                        settle(
                            &mut caller,
                            result.map(|entry| match entry {
                                BatchEntry::Random(random) => random.as_f64(),
                                BatchEntry::Now(_) => unreachable!("kind was checked"),
                            }),
                        )
                        .inspect(|value| caller.data_mut().trace.push(HostValue::Random(*value)))
                    })
                },
            )
            .map_err(wrap)?;

        linker
            .func_wrap_async(
                IMPORT_MODULE,
                "sleep",
                |mut caller: Caller<'_, HostState>, (millis,): (i64,)| {
                    Box::new(async move {
                        let duration = Duration::from_millis(millis.max(0) as u64);
                        let result = coarse(
                            caller.data_mut(),
                            ChildIdentity::Timer,
                            &format!("sleep({millis})"),
                            |ctx, headers| async move { ctx.sleep_with(duration, &headers).await },
                        )
                        .await
                        .and_then(|(_, outcome)| outcome);
                        settle(&mut caller, result)?;
                        caller.data_mut().trace.push(HostValue::Slept(millis));
                        Ok(())
                    })
                },
            )
            .map_err(wrap)?;

        linker
            .func_wrap_async(
                IMPORT_MODULE,
                "call",
                |mut caller: Caller<'_, HostState>, (ptr, len, arg): (i32, i32, i64)| {
                    Box::new(async move {
                        let result = async {
                            let function = read_string(&mut caller, ptr, len)?;
                            let result = call_child(caller.data_mut(), &function, arg, "call")
                                .await
                                .and_then(|(_, outcome)| outcome)?;
                            Ok((function, result))
                        }
                        .await;
                        let (function, result) = settle(&mut caller, result)?;
                        caller
                            .data_mut()
                            .trace
                            .push(HostValue::Call { function, result });
                        Ok(result)
                    })
                },
            )
            .map_err(wrap)?;

        linker
            .func_wrap_async(
                IMPORT_MODULE,
                "try_call",
                |mut caller: Caller<'_, HostState>, (ptr, len, arg, out): (i32, i32, i64, i32)| {
                    Box::new(async move {
                        let result = async {
                            let function = read_string(&mut caller, ptr, len)?;
                            let (child_id, outcome) =
                                call_child(caller.data_mut(), &function, arg, "try_call").await?;
                            let state = caller.data_mut();
                            let result = match outcome {
                                Ok(value) => Ok(value),
                                Err(error) => {
                                    Err(recorded_rejection(state, &child_id, error).await?)
                                }
                            };
                            Ok((function, result))
                        }
                        .await;
                        let (function, result) = settle(&mut caller, result)?;
                        let status = match &result {
                            Ok(value) => {
                                let written = write_bytes(&mut caller, out, &value.to_le_bytes());
                                settle(&mut caller, written)?;
                                0
                            }
                            Err(message) => {
                                caller.data_mut().outcome = message.clone().into_bytes();
                                FAILED
                            }
                        };
                        caller
                            .data_mut()
                            .trace
                            .push(HostValue::TryCall { function, result });
                        Ok(status)
                    })
                },
            )
            .map_err(wrap)?;

        linker
            .func_wrap_async(
                IMPORT_MODULE,
                "version",
                |mut caller: Caller<'_, HostState>, (ptr, len, latest): (i32, i32, i32)| {
                    Box::new(async move {
                        let result = async {
                            let change_id = read_string(&mut caller, ptr, len)?;
                            let ctx = caller.data().ctx.clone();
                            if let Some(playback) = &caller.data().playback {
                                playback.version(&change_id)?;
                            }
                            let version = ctx.version(&change_id, latest as u32).await?;
                            Ok((change_id, version))
                        }
                        .await;
                        let (change_id, version) = settle(&mut caller, result)?;
                        caller
                            .data_mut()
                            .trace
                            .push(HostValue::Version { change_id, version });
                        Ok(version as i32)
                    })
                },
            )
            .map_err(wrap)?;

        linker
            .func_wrap_async(
                IMPORT_MODULE,
                "http",
                |mut caller: Caller<'_, HostState>,
                 (method_ptr, method_len, url_ptr, url_len, body_ptr, body_len): (
                    i32,
                    i32,
                    i32,
                    i32,
                    i32,
                    i32,
                )| {
                    Box::new(async move {
                        let result = async {
                            let request = HttpRequest {
                                method: HttpMethod::new(read_string(
                                    &mut caller,
                                    method_ptr,
                                    method_len,
                                )?),
                                url: HttpUrl::new(read_string(&mut caller, url_ptr, url_len)?),
                                body: Body::new(read_bytes(&mut caller, body_ptr, body_len)?),
                            };
                            let cap = caller.data().request_cap;
                            if request.body.as_bytes().len() > cap.get() {
                                return Err(WasmError::HttpRequestTooLarge {
                                    cap: cap.get(),
                                    size: request.body.as_bytes().len(),
                                }
                                .into());
                            }
                            http_effect(caller.data_mut(), &request).await
                        }
                        .await;
                        let outcome = settle(&mut caller, result)?;
                        let state = caller.data_mut();
                        let status = match outcome {
                            HttpOutcome::Response(response) => {
                                state.outcome = response.body.into_bytes();
                                Some(response.status.get())
                            }
                            HttpOutcome::Failure { message } => {
                                state.outcome = message.message().as_bytes().to_vec();
                                None
                            }
                            HttpOutcome::Denied { reason } => {
                                state.outcome = reason.to_string().into_bytes();
                                None
                            }
                        };
                        state.trace.push(HostValue::Http { status });
                        Ok(status.map_or(FAILED, i32::from))
                    })
                },
            )
            .map_err(wrap)?;

        linker
            .func_wrap_async(
                IMPORT_MODULE,
                "rpc",
                |mut caller: Caller<'_, HostState>,
                 (fn_ptr, fn_len, args_ptr, args_len): (i32, i32, i32, i32)| {
                    Box::new(async move {
                        let result = async {
                            let function =
                                FunctionName::new(read_string(&mut caller, fn_ptr, fn_len)?);
                            let args = read_args(&mut caller, args_ptr, args_len)?;
                            let (child_id, outcome) =
                                rpc_child(caller.data_mut(), &function, args).await?;
                            let outcome =
                                child_outcome(caller.data_mut(), &child_id, outcome).await?;
                            Ok((function, outcome))
                        }
                        .await;
                        let (function, outcome) = settle(&mut caller, result)?;
                        let state = caller.data_mut();
                        let status = publish(state, &outcome);
                        state.trace.push(HostValue::Rpc { function, outcome });
                        Ok(status)
                    })
                },
            )
            .map_err(wrap)?;

        linker
            .func_wrap_async(
                IMPORT_MODULE,
                "detached",
                |mut caller: Caller<'_, HostState>,
                 (fn_ptr, fn_len, args_ptr, args_len): (i32, i32, i32, i32)| {
                    Box::new(async move {
                        let result = async {
                            let function =
                                FunctionName::new(read_string(&mut caller, fn_ptr, fn_len)?);
                            let args = read_args(&mut caller, args_ptr, args_len)?;
                            let handle = detached_child(caller.data_mut(), &function, args).await?;
                            Ok((function, handle))
                        }
                        .await;
                        let (function, handle) = settle(&mut caller, result)?;
                        let state = caller.data_mut();
                        state.outcome = handle.as_str().as_bytes().to_vec();
                        state.trace.push(HostValue::Detached { function, handle });
                        Ok(0i32)
                    })
                },
            )
            .map_err(wrap)?;

        linker
            .func_wrap_async(
                IMPORT_MODULE,
                "await_child",
                |mut caller: Caller<'_, HostState>, (ptr, len): (i32, i32)| {
                    Box::new(async move {
                        let result = async {
                            let handle = PromiseId::new(read_string(&mut caller, ptr, len)?);
                            let outcome = wait_for(caller.data_mut(), &handle, false).await?;
                            Ok((handle, outcome))
                        }
                        .await;
                        let (handle, outcome) = settle(&mut caller, result)?;
                        let state = caller.data_mut();
                        let status = publish(state, &outcome);
                        state.trace.push(HostValue::Awaited { handle, outcome });
                        Ok(status)
                    })
                },
            )
            .map_err(wrap)?;

        linker
            .func_wrap_async(
                IMPORT_MODULE,
                "external",
                |mut caller: Caller<'_, HostState>, (ptr, len): (i32, i32)| {
                    Box::new(async move {
                        let result = async {
                            let id = PromiseId::new(read_string(&mut caller, ptr, len)?);
                            let outcome = wait_for(caller.data_mut(), &id, true).await?;
                            Ok((id, outcome))
                        }
                        .await;
                        let (id, outcome) = settle(&mut caller, result)?;
                        let state = caller.data_mut();
                        let status = publish(state, &outcome);
                        state.trace.push(HostValue::External { id, outcome });
                        Ok(status)
                    })
                },
            )
            .map_err(wrap)?;

        linker
            .func_wrap(
                IMPORT_MODULE,
                "outcome_len",
                |caller: Caller<'_, HostState>| caller.data().outcome.len() as i32,
            )
            .map_err(wrap)?;

        linker
            .func_wrap(
                IMPORT_MODULE,
                "outcome_read",
                |mut caller: Caller<'_, HostState>, ptr: i32, cap: i32| -> wasmtime::Result<i32> {
                    let outcome = caller.data().outcome.clone();
                    let count = outcome.len().min(cap.max(0) as usize);
                    let written = write_bytes(&mut caller, ptr, &outcome[..count]);
                    settle(&mut caller, written)?;
                    Ok(count as i32)
                },
            )
            .map_err(wrap)?;

        if let Some(playback) = self.playback.clone().filter(|p| p.patched) {
            linker
                .func_wrap(
                    IMPORT_MODULE,
                    "debug",
                    move |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| {
                        // Diagnostics are best effort. Invalid addresses and excess bytes are ignored.
                        if let Some(n) = playback.debug_budget(len) {
                            if let Ok(text) = read_string(&mut caller, ptr, n) {
                                playback.debug(&text);
                            }
                        }
                    },
                )
                .map_err(wrap)?;
        }
        Ok(linker)
    }
}

fn settle<T>(caller: &mut Caller<'_, HostState>, result: Result<T>) -> wasmtime::Result<T> {
    result.map_err(|e| caller.data_mut().fail(e))
}

fn classify(
    store: &mut Store<HostState>,
    error: wasmtime::Error,
    limits: Limits,
    instantiating: bool,
) -> ClientError {
    if let Some(failure) = store.data_mut().failure.take() {
        return failure;
    }
    if error.downcast_ref::<Trap>() == Some(&Trap::OutOfFuel) {
        return WasmError::FuelExhausted(limits.fuel.get()).into();
    }
    if let Some(desired) = store.data().governor.denied() {
        return WasmError::MemoryLimit {
            cap: limits.memory.get(),
            desired,
        }
        .into();
    }
    if instantiating {
        WasmError::Instantiate(error.to_string()).into()
    } else {
        WasmError::Trap(error.to_string()).into()
    }
}

async fn fine(state: &mut HostState, kind: FineKind) -> Result<BatchEntry> {
    let ctx = state.ctx.clone();
    loop {
        let next = ctx.peek_next().await;
        match next.stored {
            Some(stored) => {
                let batch = Batch::of_promise(&stored)?;
                let index = state.pending.consumed;
                match batch.get(index) {
                    Some(entry) if kind.matches(entry) => {
                        if let Some(playback) = &state.playback {
                            playback.consumed_value();
                        }
                        state.pending.consumed += 1;
                        return Ok(*entry);
                    }
                    Some(entry) => {
                        return Err(ClientError::Nondeterminism {
                            child_id: format!("{}#journal/{index}", stored.id),
                            expected: entry.identity(),
                            found: kind.identity(),
                        })
                    }
                    None if ChildIdentity::of(&stored)
                        == ChildIdentity::Function(FLUSH_FUNCTION.to_owned())
                        && ParamHeaders::of(&stored).get(WAIT_HEADER).is_none() =>
                    {
                        ctx.flush(&batch.headers()?).await?;
                        state.pending.reset();
                    }
                    None => {
                        return Err(ClientError::Nondeterminism {
                            child_id: stored.id.clone(),
                            expected: ChildIdentity::of(&stored),
                            found: kind.identity(),
                        })
                    }
                }
            }
            None if state.playback.is_some() => {
                let playback = state.playback.as_ref().unwrap();
                let index = state.pending.consumed;
                let entry = playback.tail_entry(index, kind.identity())?;
                state.pending.consumed += 1;
                return Ok(entry);
            }
            None if state.pending.buffer.len() >= state.limits.batch.get() => {
                ctx.flush(&state.pending.buffer.headers()?).await?;
                state.pending.reset();
            }
            None => {
                let entry = kind.produce();
                state.pending.buffer.push(entry);
                return Ok(entry);
            }
        }
    }
}

async fn coarse<T, F, Fut>(
    state: &mut HostState,
    identity: ChildIdentity,
    operation: &str,
    call: F,
) -> Result<(String, Result<T>)>
where
    F: FnOnce(Context, ParamHeaders) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let ctx = state.ctx.clone();
    let next = ctx.peek_next().await;
    let consumed = state.pending.consumed;
    let headers = match &next.stored {
        Some(stored) => {
            let batch = Batch::of_promise(stored)?;
            if let Some(entry) = batch.get(consumed) {
                return Err(ClientError::Nondeterminism {
                    child_id: format!("{}#journal/{consumed}", stored.id),
                    expected: entry.identity(),
                    found: identity,
                });
            }
            let recorded = ParamHeaders::of(stored);
            if let Some(previous) = recorded.get(CALL_HEADER) {
                if previous != operation {
                    return Err(ClientError::Nondeterminism {
                        child_id: stored.id.clone(),
                        expected: ChildIdentity::Function(previous.into()),
                        found: ChildIdentity::Function(operation.into()),
                    });
                }
            } else if let Some(playback) = &state.playback {
                // Older records cannot distinguish call modes or timer durations.
                if ChildIdentity::of(stored) == identity {
                    return Err(playback.insufficient());
                }
            }
            batch.headers()?
        }
        None => {
            if let Some(playback) = &state.playback {
                playback.check_tail(consumed, identity.clone())?;
                return Err(playback.new_effect(next.id, format!("{operation} {identity}")));
            }
            state.pending.buffer.headers()?
        }
    };
    let headers = if state.marked {
        headers.with(CALL_HEADER, operation)
    } else {
        headers
    };
    let outcome = call(ctx, headers).await;
    state.pending.reset();
    Ok((next.id, outcome))
}

async fn call_child(
    state: &mut HostState,
    function: &str,
    arg: i64,
    operation: &str,
) -> Result<(String, Result<i64>)> {
    let args = vec![codec::encode(&arg)?];
    let (child_id, outcome) = coarse(
        state,
        ChildIdentity::Function(function.to_owned()),
        operation,
        |ctx, headers| {
            let function = function.to_owned();
            async move { ctx.step_with(&function, args, &headers).await }
        },
    )
    .await?;
    let outcome = outcome.and_then(|value| {
        codec::decode::<i64>(&value)?
            .ok_or_else(|| ClientError::Rejected(format!("child {function} returned no integer")))
    });
    Ok((child_id, outcome))
}

fn read_args(caller: &mut Caller<'_, HostState>, ptr: i32, len: i32) -> Result<JsonArgs> {
    let cap = caller.data().request_cap;
    let size = len as u32 as usize;
    if size > cap.get() {
        return Err(WasmError::ChildArgsTooLarge {
            cap: cap.get(),
            size,
        }
        .into());
    }
    JsonArgs::parse(&read_bytes(caller, ptr, len)?)
}

fn publish(state: &mut HostState, outcome: &std::result::Result<String, String>) -> i32 {
    match outcome {
        Ok(text) => {
            state.outcome = text.clone().into_bytes();
            0
        }
        Err(message) => {
            state.outcome = message.clone().into_bytes();
            FAILED
        }
    }
}

async fn child_outcome(
    state: &HostState,
    child_id: &str,
    outcome: Result<Value>,
) -> Result<std::result::Result<String, String>> {
    match outcome {
        Ok(value) => Ok(Ok(result_text(&value)?)),
        Err(error) => Ok(Err(rejection_text(
            &recorded_rejection(state, child_id, error).await?,
        ))),
    }
}

async fn rpc_child(
    state: &mut HostState,
    function: &FunctionName,
    args: JsonArgs,
) -> Result<(String, Result<Value>)> {
    let args = args.encode()?;
    coarse(
        state,
        ChildIdentity::Function(function.as_str().to_owned()),
        "rpc",
        |ctx, headers| {
            let function = function.clone();
            async move { ctx.rpc_with(function.as_str(), args, &headers).await }
        },
    )
    .await
}

async fn detached_child(
    state: &mut HostState,
    function: &FunctionName,
    args: JsonArgs,
) -> Result<PromiseId> {
    let args = args.encode()?;
    let (_, handle) = coarse(
        state,
        ChildIdentity::Function(function.as_str().to_owned()),
        "detached",
        |ctx, headers| {
            let function = function.clone();
            async move { ctx.detached_with(function.as_str(), args, &headers).await }
        },
    )
    .await?;
    handle.map(PromiseId::new)
}

async fn wait_for(
    state: &mut HostState,
    id: &PromiseId,
    create: bool,
) -> Result<std::result::Result<String, String>> {
    if state.marked {
        mark_wait(state, id, create).await?;
    } else if let Some(playback) = &state.playback {
        return Err(playback.insufficient());
    } else {
        flush_before_wait(state).await?;
    }
    let ctx = state.ctx.clone();
    let outcome = if create {
        ctx.external(id.as_str()).await
    } else {
        ctx.await_handle(id.as_str()).await
    };
    child_outcome(state, id.as_str(), outcome).await
}

async fn mark_wait(state: &mut HostState, id: &PromiseId, create: bool) -> Result<()> {
    let next = state.ctx.peek_next().await;
    let sequence = next
        .id
        .rsplit('/')
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| ClientError::Terminal("invalid wait sequence".into()))?;
    let wait = Wait {
        kind: if create { "external" } else { "await_child" }.into(),
        target: id.as_str().into(),
        sequence,
    };
    let identity = |w: &Wait| ChildIdentity::Function(format!("{}({})", w.kind, w.target));
    let headers = if let Some(stored) = &next.stored {
        let batch = Batch::of_promise(stored)?;
        if let Some(entry) = batch.get(state.pending.consumed) {
            return Err(ClientError::Nondeterminism {
                child_id: format!("{}#journal/{}", stored.id, state.pending.consumed),
                expected: entry.identity(),
                found: identity(&wait),
            });
        }
        let recorded = ParamHeaders::of(stored)
            .get(WAIT_HEADER)
            .map(serde_json::from_str::<Wait>)
            .transpose()?;
        if recorded.as_ref() != Some(&wait) {
            return Err(ClientError::Nondeterminism {
                child_id: stored.id.clone(),
                expected: recorded
                    .as_ref()
                    .map(identity)
                    .unwrap_or_else(|| ChildIdentity::of(stored)),
                found: identity(&wait),
            });
        }
        batch.headers()?
    } else {
        if let Some(playback) = &state.playback {
            playback.check_tail(state.pending.consumed, identity(&wait))?;
            return Err(playback.new_effect(next.id, format!("{}({})", wait.kind, wait.target)));
        }
        state.pending.buffer.headers()?
    };
    state
        .ctx
        .flush(&headers.with(WAIT_HEADER, serde_json::to_string(&wait)?))
        .await?;
    state.pending.reset();
    Ok(())
}

// Runs started before wait markers retain their existing child numbering.
async fn flush_before_wait(state: &mut HostState) -> Result<()> {
    let ctx = state.ctx.clone();
    let next = ctx.peek_next().await;
    let consumed = state.pending.consumed;
    match next.stored {
        None if state.pending.buffer.is_empty() => Ok(()),
        None => {
            ctx.flush(&state.pending.buffer.headers()?).await?;
            state.pending.reset();
            Ok(())
        }
        Some(_) if consumed == 0 => Ok(()),
        Some(stored) => {
            let batch = Batch::of_promise(&stored)?;
            let identity = ChildIdentity::of(&stored);
            if identity == ChildIdentity::Function(FLUSH_FUNCTION.to_owned())
                && batch.len() == consumed
            {
                ctx.flush(&batch.headers()?).await?;
                state.pending.reset();
                Ok(())
            } else {
                Err(ClientError::Nondeterminism {
                    child_id: stored.id,
                    expected: identity,
                    found: ChildIdentity::Function(EXTERNAL_WAIT.to_owned()),
                })
            }
        }
    }
}

async fn http_effect(state: &mut HostState, request: &HttpRequest) -> Result<HttpOutcome> {
    let args = vec![codec::encode(request)?];
    let (_, outcome) = coarse(
        state,
        ChildIdentity::Function(HTTP_FUNCTION.to_owned()),
        "http",
        |ctx, headers| async move { ctx.step_with(HTTP_FUNCTION, args, &headers).await },
    )
    .await?;
    let value = outcome?;
    codec::decode::<HttpOutcome>(&value)?
        .ok_or_else(|| ClientError::Rejected("http child returned no outcome".into()))
}

async fn recorded_rejection(
    state: &HostState,
    child_id: &str,
    error: ClientError,
) -> Result<String> {
    let terminates = matches!(
        error,
        ClientError::Nondeterminism { .. }
            | ClientError::Interrupted { .. }
            | ClientError::Transient(_)
            | ClientError::Terminal(_)
            | ClientError::ReplayStopped
    ) || is_suspension(&error);
    if terminates {
        return Err(error);
    }
    match PromiseClient::new(state.transport.clone())
        .get(child_id)
        .await
    {
        Ok(child) if child.is_settled() && !child.is_resolved() => {
            Ok(child.value.data.unwrap_or_else(|| "rejected".to_owned()))
        }
        _ => Err(error),
    }
}

fn guest_memory(caller: &mut Caller<'_, HostState>) -> Result<Memory> {
    caller
        .get_export("memory")
        .and_then(Extern::into_memory)
        .ok_or_else(|| ClientError::from(WasmError::Trap("guest exports no memory".into())))
}

fn read_bytes(caller: &mut Caller<'_, HostState>, ptr: i32, len: i32) -> Result<Vec<u8>> {
    let memory = guest_memory(caller)?;
    let (start, len) = (ptr as u32 as usize, len as u32 as usize);
    memory
        .data(&caller)
        .get(start..start.saturating_add(len))
        .map(<[u8]>::to_vec)
        .ok_or_else(|| WasmError::Trap("read out of bounds".into()).into())
}

fn read_string(caller: &mut Caller<'_, HostState>, ptr: i32, len: i32) -> Result<String> {
    String::from_utf8(read_bytes(caller, ptr, len)?)
        .map_err(|_| WasmError::Trap("string is not utf-8".into()).into())
}

fn write_bytes(caller: &mut Caller<'_, HostState>, ptr: i32, bytes: &[u8]) -> Result<()> {
    let memory = guest_memory(caller)?;
    memory
        .write(caller, ptr as u32 as usize, bytes)
        .map_err(|_| WasmError::Trap("write out of bounds".into()).into())
}

fn first_i64(args: &[Value]) -> Result<i64> {
    let Some(first) = args.first() else {
        return Ok(0);
    };
    match codec::decode::<Vec<i64>>(first) {
        Ok(Some(list)) => Ok(list.first().copied().unwrap_or(0)),
        _ => Ok(codec::decode::<i64>(first)?.unwrap_or(0)),
    }
}
