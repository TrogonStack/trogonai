use std::rc::Rc;
use std::sync::{Arc, Mutex};

use crate::{
    ROOT,
    store::Store,
    trogon::trial::provider::{self, Script},
    workspace,
};
use anyhow::Result;
use async_trait::async_trait;
use serde_json::{Value, json};
use trogonai_harness_acp::{
    embedding::SessionRuntime,
    jsonrpc::FrameSink,
    prompt::handle_prompt::AcpPromptHandler,
    prompt_seam::{PromptError, PromptHandler, PromptHandles, PromptRequest, TerminalOutcome},
    server::{ServerHost, ServerState, current_target_os},
    wasm_sessions::WasmSessionBackend,
};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_contracts::provider::{
    EventStream, HostProviderBinding, ProviderError, ProviderRequest, StreamEvent, StreamProvider,
};
use trogonai_harness_host::{
    CancelToken, CheckerError, ContractChecker, Entropy, NoEnvironment, Tracer,
    memory::{
        FixedClock, FixedEntropy, FixedTimer, MemoryFileSystem, OfflineTransport,
        SequentialEntropy, memory_host_builder,
    },
};
use trogonai_harness_tooling::{
    Progress, ProviderResponse, SearchProvider, SearchProviderError, WebSearchPolicy,
};
use trogonai_harness_types::{
    FinishReason, ModelId, ProviderCompletion, SessionId, ToolCall, ToolCallId, ToolName,
    contract::{Baseline, CheckOutcome, CheckReport, ContractVerdict, TaskContract},
};

pub struct Model {
    pub script: Script,
    pub binding: HostProviderBinding,
    pub first_step: u32,
    pub interrupt: bool,
    pub reviews: Mutex<Vec<Value>>,
    pub requests: Mutex<Vec<Value>>,
}

#[async_trait]
impl StreamProvider for Model {
    fn host_binding(&self) -> Option<HostProviderBinding> {
        Some(self.binding)
    }

    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        #[cfg(feature = "hosted")]
        crate::authority::check()
            .map_err(|_| ProviderError::BadRequest("policy withdrawn".into()))?;
        let tools = request
            .tools
            .iter()
            .map(|t| t.name.to_string())
            .collect::<Vec<_>>();
        let review = tools == ["permission_decision"];
        let trace = if review {
            &self.reviews
        } else {
            &self.requests
        };
        let step = {
            let mut requests = trace.lock().unwrap_or_else(|e| e.into_inner());
            let step = requests.len() as u32 + if review { 0 } else { self.first_step };
            requests.push(json!({
                "step":step, "model":request.model, "messages":request.messages, "tools":request.tools,
                "choice":format!("{:?}",request.tool_choice), "max_output_tokens":request.options.max_output_tokens, "vision":format!("{:?}", request.options.vision)
            }));
            step
        };
        if self.interrupt && !review && step == crate::recovery::FINAL_STEP {
            // The request reached the provider, but no answer or claim was produced.
            return std::future::pending().await;
        }
        let mut events = vec![];
        let reply = provider::respond(
            self.script,
            step,
            &tools,
            &json!(request.messages).to_string(),
        )
        .map_err(ProviderError::BadRequest)?;
        let mut completion = ProviderCompletion::default();
        match reply {
            provider::Reply::Answer(text) => {
                events.push(Ok(StreamEvent::Content(text.clone())));
                completion.content = Some(text);
                completion.finish_reason = Some(FinishReason::Stop);
            }
            provider::Reply::Call(call) => {
                if !tools.contains(&call.name) {
                    return Err(ProviderError::BadRequest("missing selected tool".into()));
                }
                let kind = if review { "review" } else { "action" };
                let id = ToolCallId::new(format!("{kind}-{step}"))
                    .map_err(|e| ProviderError::Malformed(e.to_string()))?;
                let name = ToolName::new(call.name)
                    .map_err(|e| ProviderError::Malformed(e.to_string()))?;
                events.push(Ok(StreamEvent::ToolCallStarted {
                    id: id.clone(),
                    name: name.clone(),
                }));
                events.push(Ok(StreamEvent::ToolArguments {
                    id: id.clone(),
                    chunk: call.arguments.clone(),
                }));
                completion
                    .tool_calls
                    .push(ToolCall::local(id, name, call.arguments));
                completion.finish_reason = Some(FinishReason::ToolCalls);
            }
        }
        events.push(Ok(StreamEvent::Finished(Box::new(completion))));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![])
    }
}

#[derive(Default)]
struct Offline(WebSearchPolicy);
impl FrameSink for Offline {
    fn send(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
}
#[async_trait]
impl SearchProvider for Offline {
    fn policy(&self) -> &WebSearchPolicy {
        &self.0
    }
    async fn execute(
        &self,
        _: trogonai_harness_tooling::ProviderRequest,
        _: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        Err(SearchProviderError::ProviderUnavailable)
    }
}

struct Handler(Option<TaskContract>);
#[async_trait(?Send)]
impl PromptHandler<OfflineTransport> for Handler {
    async fn handle_prompt(
        &self,
        handles: PromptHandles<OfflineTransport>,
        request: PromptRequest,
    ) -> Result<TerminalOutcome, PromptError> {
        if !handles.session.contract_started.get() {
            *handles.session.contract_request.borrow_mut() = self.0.clone();
        }
        AcpPromptHandler.handle_prompt(handles, request).await
    }
}

#[derive(Default)]
pub struct Checks(pub Mutex<Vec<bool>>);

struct Checker {
    files: MemoryFileSystem,
    checks: Arc<Checks>,
}

#[async_trait(?Send)]
impl ContractChecker for Checker {
    async fn baseline(&self, contract: &TaskContract) -> Result<Baseline, CheckerError> {
        if !contract.protected().is_empty()
            || contract.checks().len() != 1
            || contract.checks()[0].program() != "verify-workspace"
            || !contract.checks()[0].args().is_empty()
        {
            return Err(CheckerError::Failed("unsupported contract".into()));
        }
        Ok(Baseline::new([]))
    }
    async fn evaluate(
        &self,
        contract: &TaskContract,
        _: &Baseline,
        cancel: &CancelToken,
    ) -> Result<ContractVerdict, CheckerError> {
        if cancel.is_cancelled() {
            return Err(CheckerError::Cancelled);
        }
        let correct = workspace::matches(&self.files, true);
        self.checks
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(correct);
        let result = if correct {
            CheckOutcome::Passed
        } else {
            CheckOutcome::Failed {
                code: Some(1),
                tail: "workspace bytes do not match the goal".into(),
            }
        };
        Ok(ContractVerdict::judge(vec![CheckReport::new(
            contract.checks()[0].id().clone(),
            result,
        )]))
    }
}

pub fn identity() -> SessionId {
    trogonai_harness_session::layout::generate_session_id(
        &FixedClock::new(),
        &FixedEntropy::zeroed(),
    )
}

// Only the paired session name is fixed. Reusing those bytes for reply
// receipts would collapse equal usage and reject the next different count.
struct TrialEntropy {
    session: FixedEntropy,
    minted: std::sync::atomic::AtomicBool,
    draws: SequentialEntropy,
    resumed: bool,
}

impl TrialEntropy {
    fn new(session: FixedEntropy, resumed: bool) -> Self {
        Self {
            session,
            minted: false.into(),
            draws: SequentialEntropy::new(),
            resumed,
        }
    }
}

impl Entropy for TrialEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        if bytes.len() == 9 && !self.minted.swap(true, std::sync::atomic::Ordering::Relaxed) {
            self.session.fill(bytes);
        } else {
            self.draws.fill(bytes);
            // The two guest processes use disjoint event ID spaces.
            if let Some(first) = bytes.first_mut() {
                *first = (*first & 0x7f) | (u8::from(self.resumed) << 7);
            }
        }
    }
}

#[test]
fn only_the_session_identity_is_pinned() {
    use trogonai_harness_session::event_log::EventIdentifier;
    let fresh = TrialEntropy::new(FixedEntropy::zeroed(), false);
    assert_eq!(
        trogonai_harness_session::layout::generate_session_id(&FixedClock::new(), &fresh),
        identity()
    );
    let one = EventIdentifier::generate(&fresh);
    let two = EventIdentifier::generate(&fresh);
    let resumed = TrialEntropy::new(FixedEntropy::zeroed(), true);
    let three = EventIdentifier::generate(&resumed);
    assert!(one != two && one != three && two != three);
}

pub struct GuestSession {
    pub files: MemoryFileSystem,

    pub store: Store,
    pub checks: Arc<Checks>,
}

impl GuestSession {
    pub async fn open(
        &self,
        cfg: LaunchConfig<OfflineTransport>,
        completion: bool,
        resume: bool,
    ) -> Result<SessionRuntime<OfflineTransport>> {
        self.open_with(cfg, resume, ROOT, FixedEntropy::zeroed(), Rc::new(Handler(if completion && !resume {
            Some(TaskContract::from_json(
                r#"{"id":"configuration","goal":"Preserve the comment and change only the port and debug setting","checks":[{"id":"exact","run":["verify-workspace"]}],"max_attempts":1}"#,
            )?)
        } else { None }))).await
    }

    pub async fn open_with(
        &self,
        cfg: LaunchConfig<OfflineTransport>,
        resume: bool,
        root: &str,
        entropy: FixedEntropy,
        handler: Rc<dyn PromptHandler<OfflineTransport>>,
    ) -> Result<SessionRuntime<OfflineTransport>> {
        let clock = FixedClock::new();
        let id = trogonai_harness_session::layout::generate_session_id(&clock, &entropy);
        let timer = Arc::new(FixedTimer::on(clock.clone()));
        let platform = memory_host_builder(self.files.clone())
            .with_working_directory(root)
            .build();
        let checker = Arc::new(Checker {
            files: self.files.clone(),
            checks: self.checks.clone(),
        });
        let host = ServerHost {
            clock: Arc::new(clock.clone()),
            timer: timer.clone(),
            entropy: Arc::new(TrialEntropy::new(entropy, resume)),
            files: platform.shared_files(),
            environment: Arc::new(NoEnvironment),
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
            home: None,
            search: Arc::new(Offline::default()),
            log_options: Default::default(),
            platform,
            managed_executions: Arc::new(
                trogonai_harness_tooling::managed_execution::Runtime::init(
                    None,
                    Arc::new(clock),
                    timer,
                    current_target_os(),
                ),
            ),
            login_shell: None,
            usage_ledger: None,
            language: None,
            telemetry: None,
            contract_checker: Some(Rc::new(move |root| {
                (root == std::path::Path::new(ROOT))
                    .then(|| checker.clone() as Arc<dyn ContractChecker>)
            })),
        };
        let state = ServerState::new(cfg, Box::new(Offline::default()), host)
            .with_libtrogonai_capabilities();
        let backend = Rc::new(WasmSessionBackend::new(self.store.clone()));
        let runtime = if resume {
            SessionRuntime::load_with_preferences(state, backend, handler, &id, &Default::default())
                .await
        } else {
            SessionRuntime::open(state, backend, handler).await
        }
        .map_err(anyhow::Error::msg)?;
        anyhow::ensure!(runtime.id() == &id, "unexpected session identity");
        Ok(runtime)
    }
}
