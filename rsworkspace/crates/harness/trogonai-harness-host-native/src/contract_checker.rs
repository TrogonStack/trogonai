//! Task-contract checks from the `contract-checker` WebAssembly component.
//!
//! The agent never runs an acceptance check or digests a protected file
//! itself: it asks the component behind the typed `trogonstack:trogonai-contract`
//! interface, and this module is the native host for it. The component's
//! imports are the language-server client's, served by the same host code
//! under a policy fixed per call: a process starts only when it is exactly one
//! of the checks of the contract being judged, in the workspace root, and
//! files are read only inside that root. A checker that asks for anything
//! else is refused by the host, whatever it was built to do.
//!
//! Each call gets a fresh instance on a thread of its own, because the turn
//! loop is not on a runtime the engine can drive and nothing a checker learns
//! should outlive the verdict it was asked for. Cancellation wakes a waiting
//! instance and traps a computing guest at its next epoch tick. Dropping the
//! instance releases any running check to its process supervisor for cleanup.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_channel::oneshot;
use trogon_std::env::{ReadEnv as _, SystemEnv};
use trogonai_harness_host::{CancelToken, CheckerError, ContractChecker};
use trogonai_harness_types::contract::{
    Baseline, CheckOutcome, CheckReport, ContractVerdict, PathChange, PathChangeKind, TaskContract,
};
use trogonai_harness_types::{CheckId, ContentHash};
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder, UpdateDeadline};
use wasmtime_wasi::clocks::{WasiClocksCtx, WasiClocksCtxView, WasiClocksView};

use crate::language_services::process_host::{self, AllowedCommand, LspProcesses};
use crate::language_services::workspace_host::{self, LspReads};

#[allow(missing_docs)]
pub(crate) mod bindings;

use bindings::trogonstack::trogonai_contract::types as wit;
use bindings::{ContractChecker as ContractCheckerWorld, ContractCheckerPre};

mod constants;
use constants::{MEMORY_BYTES, SLACK, TICK, WORKSPACE_ID};

/// Why the component could not be prepared.
#[derive(Debug, thiserror::Error)]
pub enum ContractCheckerLoadError {
    /// The component file could not be read.
    #[error("could not read the contract-checker component at {path}: {source}")]
    Read {
        /// Where it was looked for.
        path: String,
        /// What reading it said.
        source: std::io::Error,
    },
    /// The engine could not be configured.
    #[error("could not prepare the contract-checker engine: {0}")]
    Engine(String),
}

/// A loaded contract-checker component, ready to judge contracts.
#[derive(Clone)]
pub struct ContractCheckerComponent {
    prepared: Arc<Prepared>,
    pass_env: Arc<[String]>,
}

struct Prepared {
    engine: Engine,
    bytes: Vec<u8>,
    instance: OnceLock<Result<ContractCheckerPre<CheckerState>, String>>,
}

impl Prepared {
    /// The compiled component, compiling it now if nothing has yet.
    ///
    /// Whoever gets here first compiles; anyone else waits for that result
    /// rather than racing it, so a call that arrives before the background
    /// compile started still gets the real component.
    fn instance(&self) -> &Result<ContractCheckerPre<CheckerState>, String> {
        self.instance.get_or_init(|| compile(&self.engine, &self.bytes))
    }
}

impl std::fmt::Debug for ContractCheckerComponent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ContractCheckerComponent")
            .field("compiled", &self.prepared.instance.get().is_some())
            .finish_non_exhaustive()
    }
}

impl ContractCheckerComponent {
    /// The component at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`ContractCheckerLoadError`] when the file cannot be read or the
    /// engine cannot be configured.
    pub fn from_file(path: &Path) -> Result<Self, ContractCheckerLoadError> {
        let bytes = std::fs::read(path).map_err(|source| ContractCheckerLoadError::Read {
            path: path.display().to_string(),
            source,
        })?;
        Self::from_bytes(bytes)
    }

    /// The component in `bytes`, compiled on first use.
    ///
    /// # Errors
    ///
    /// Returns [`ContractCheckerLoadError::Engine`] when the engine cannot be
    /// configured.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, ContractCheckerLoadError> {
        let mut config = Config::new();
        config.wasm_component_model_async(true);
        config.epoch_interruption(true);
        let engine = Engine::new(&config).map_err(|error| ContractCheckerLoadError::Engine(error.to_string()))?;
        let prepared = Arc::new(Prepared {
            engine,
            bytes,
            instance: OnceLock::new(),
        });
        // Compiling starts now so the first verdict does not wait for it; a
        // thread that cannot be spawned only means the first call compiles.
        let compiling = Arc::clone(&prepared);
        let _ = std::thread::Builder::new()
            .name("trogonai-contract-compile".to_owned())
            .spawn(move || {
                let _ = compiling.instance();
            });
        Ok(Self {
            prepared,
            pass_env: Arc::from([]),
        })
    }

    /// The same component, handing every check the current value of each
    /// variable in `names` that is set, on top of the fixed baseline.
    ///
    /// The list belongs to whoever launches the host: neither a contract nor
    /// the component can widen it, so a check sees nothing the person did not
    /// choose to pass.
    #[must_use]
    pub fn with_pass_env(self, names: Vec<String>) -> Self {
        Self {
            pass_env: Arc::from(names),
            ..self
        }
    }

    /// A checker that judges contracts against the workspace at `root`.
    #[must_use]
    pub fn checker(&self, root: PathBuf) -> Arc<dyn ContractChecker> {
        Arc::new(WasmContractChecker {
            prepared: Arc::clone(&self.prepared),
            root,
            pass_env: Arc::clone(&self.pass_env),
        })
    }
}

fn compile(engine: &Engine, bytes: &[u8]) -> Result<ContractCheckerPre<CheckerState>, String> {
    let component = Component::new(engine, bytes).map_err(|error| error.to_string())?;
    let mut linker = Linker::<CheckerState>::new(engine);
    wasmtime_wasi::p3::clocks::add_to_linker(&mut linker).map_err(|error| error.to_string())?;
    process_host::add_to_linker(&mut linker, |state| &mut state.processes).map_err(|error| error.to_string())?;
    workspace_host::add_to_linker(&mut linker, |state| &mut state.reads).map_err(|error| error.to_string())?;
    crate::language_services::bindings::trogonstack::trogonai_tool::execution_values::add_to_linker::<
        CheckerState,
        HasSelf<CheckerState>,
    >(&mut linker, |state| state)
    .map_err(|error| error.to_string())?;
    crate::language_services::bindings::trogonstack::trogonai_tool::types::add_to_linker::<
        CheckerState,
        HasSelf<CheckerState>,
    >(&mut linker, |state| state)
    .map_err(|error| error.to_string())?;
    wit::add_to_linker::<CheckerState, HasSelf<CheckerState>>(&mut linker, |state| state)
        .map_err(|error| error.to_string())?;
    let pre = linker.instantiate_pre(&component).map_err(|error| error.to_string())?;
    ContractCheckerPre::new(pre).map_err(|error| error.to_string())
}

/// Everything one instance's store holds.
struct CheckerState {
    clocks: WasiClocksCtx,
    table: ResourceTable,
    limits: StoreLimits,
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
    processes: LspProcesses,
    reads: LspReads,
}

impl WasiClocksView for CheckerState {
    fn clocks(&mut self) -> WasiClocksCtxView<'_> {
        WasiClocksCtxView {
            ctx: &mut self.clocks,
            table: &mut self.table,
        }
    }
}

impl crate::language_services::bindings::trogonstack::trogonai_tool::execution_values::Host for CheckerState {}
impl crate::language_services::bindings::trogonstack::trogonai_tool::types::Host for CheckerState {}
impl wit::Host for CheckerState {}

/// Judges contracts through the component, against one workspace root.
struct WasmContractChecker {
    prepared: Arc<Prepared>,
    root: PathBuf,
    pass_env: Arc<[String]>,
}

/// What one call asks the guest.
enum Operation {
    Baseline,
    Evaluate(wit::Baseline),
}

/// What one call got back.
enum Answer {
    Baseline(wit::Baseline),
    Verdict(wit::Verdict),
}

#[async_trait(?Send)]
impl ContractChecker for WasmContractChecker {
    async fn baseline(&self, contract: &TaskContract) -> Result<Baseline, CheckerError> {
        match self.call(contract, Operation::Baseline, &CancelToken::new()).await? {
            Answer::Baseline(baseline) => baseline_in(&baseline),
            Answer::Verdict(_) => Err(CheckerError::Failed(
                "the checker answered a baseline request with a verdict".to_owned(),
            )),
        }
    }

    async fn evaluate(
        &self,
        contract: &TaskContract,
        baseline: &Baseline,
        cancel: &CancelToken,
    ) -> Result<ContractVerdict, CheckerError> {
        match self
            .call(contract, Operation::Evaluate(baseline_out(baseline)), cancel)
            .await?
        {
            Answer::Verdict(verdict) => verdict_in(verdict),
            Answer::Baseline(_) => Err(CheckerError::Failed(
                "the checker answered an evaluation with a baseline".to_owned(),
            )),
        }
    }
}

impl WasmContractChecker {
    async fn call(
        &self,
        contract: &TaskContract,
        operation: Operation,
        cancel: &CancelToken,
    ) -> Result<Answer, CheckerError> {
        let budget = match operation {
            Operation::Baseline => SLACK,
            Operation::Evaluate(_) => contract
                .checks()
                .iter()
                .map(|check| check.timeout())
                .fold(SLACK, Duration::saturating_add),
        };
        let allowed = contract
            .checks()
            .iter()
            .map(|check| AllowedCommand {
                program: check.program().to_owned(),
                args: check.args().to_vec(),
                env: BTreeMap::new(),
            })
            .collect();
        let root = std::fs::canonicalize(&self.root).unwrap_or_else(|_| self.root.clone());
        let job = Job {
            prepared: Arc::clone(&self.prepared),
            workspace: wit::Workspace {
                id: WORKSPACE_ID.to_owned(),
                root: root.to_string_lossy().into_owned(),
            },
            root,
            contract: contract_out(contract),
            allowed,
            // Read at each call, so a check sees the value the variable has
            // now, as the model's own shell would.
            passed_env: self
                .pass_env
                .iter()
                .filter_map(|name| SystemEnv.var(name).ok().map(|value| (name.clone(), value)))
                .collect(),
            operation,
            budget,
            cancel: cancel.clone(),
        };
        let (answer, receiver) = oneshot::channel();
        std::thread::Builder::new()
            .name("trogonai-contract-check".to_owned())
            .spawn(move || {
                let _ = answer.send(job.run());
            })
            .map_err(|error| CheckerError::Failed(error.to_string()))?;
        let answered = receiver
            .await
            .map_err(|_| CheckerError::Failed("the checker thread stopped".to_owned()))?;
        if cancel.is_cancelled() && answered.is_err() {
            return Err(CheckerError::Cancelled);
        }
        answered
    }
}

/// One call, carried to the thread that runs it.
struct Job {
    prepared: Arc<Prepared>,
    workspace: wit::Workspace,
    root: PathBuf,
    contract: wit::Contract,
    allowed: Vec<AllowedCommand>,
    passed_env: BTreeMap<String, String>,
    operation: Operation,
    budget: Duration,
    cancel: CancelToken,
}

impl Job {
    fn run(self) -> Result<Answer, CheckerError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(|error| CheckerError::Failed(error.to_string()))?;
        let ticking = Arc::new(AtomicBool::new(true));
        let ticker = {
            let engine = self.prepared.engine.clone();
            let ticking = Arc::clone(&ticking);
            std::thread::Builder::new()
                .name("trogonai-contract-epoch".to_owned())
                .spawn(move || {
                    while ticking.load(Ordering::Relaxed) {
                        std::thread::sleep(TICK);
                        engine.increment_epoch();
                    }
                })
                .ok()
        };
        // Epochs interrupt guest computation. A guest parked on a silent
        // child also needs a wakeup while its Wasm code is suspended.
        let cancel = self.cancel.clone();
        let budget = self.budget;
        let answered = runtime.block_on(async {
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err(CheckerError::Cancelled),
                answer = tokio::time::timeout(budget, self.instantiate_and_call()) => {
                    answer.unwrap_or_else(|_| Err(CheckerError::Failed(
                        "the contract checker exceeded its deadline".to_owned(),
                    )))
                }
            }
        });
        ticking.store(false, Ordering::Relaxed);
        if let Some(ticker) = ticker {
            let _ = ticker.join();
        }
        answered
    }

    async fn instantiate_and_call(self) -> Result<Answer, CheckerError> {
        let prepared = &self.prepared;
        let pre = prepared
            .instance()
            .as_ref()
            .map_err(|error| CheckerError::Failed(error.clone()))?
            .clone();
        let mut store = Store::new(
            &prepared.engine,
            CheckerState {
                clocks: WasiClocksCtx::default(),
                table: ResourceTable::new(),
                limits: StoreLimitsBuilder::new()
                    .memory_size(MEMORY_BYTES)
                    .instances(8)
                    .tables(8)
                    .memories(4)
                    .build(),
                deadline: Instant::now() + self.budget,
                cancelled: Arc::clone(self.cancel.as_flag()),
                processes: LspProcesses::forwarding_stderr(self.allowed, vec![self.root.clone()])
                    .passing_env(self.passed_env),
                reads: LspReads::listing([(WORKSPACE_ID.to_owned(), self.root.clone())]),
            },
        );
        store.limiter(|state| &mut state.limits);
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(|store| {
            let state = store.data();
            if state.cancelled.load(Ordering::Relaxed) {
                return Err(wasmtime::Error::msg("the contract evaluation was cancelled"));
            }
            if Instant::now() >= state.deadline {
                return Err(wasmtime::Error::msg("the contract checker exceeded its deadline"));
            }
            Ok(UpdateDeadline::Yield(1))
        });
        let guest: ContractCheckerWorld = pre
            .instantiate_async(&mut store)
            .await
            .map_err(|error| CheckerError::Failed(error.to_string()))?;
        let workspace = self.workspace;
        let contract = self.contract;
        let called = match self.operation {
            Operation::Baseline => store
                .run_concurrent(async |accessor| {
                    guest
                        .trogonstack_trogonai_contract_checker()
                        .call_take_baseline(accessor, workspace, contract)
                        .await
                })
                .await
                .and_then(|called| called)
                .map(|answered| answered.map(Answer::Baseline)),
            Operation::Evaluate(baseline) => store
                .run_concurrent(async |accessor| {
                    guest
                        .trogonstack_trogonai_contract_checker()
                        .call_evaluate(accessor, workspace, contract, baseline)
                        .await
                })
                .await
                .and_then(|called| called)
                .map(|answered| answered.map(Answer::Verdict)),
        };
        match called {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(error)) => Err(error_in(error)),
            Err(trap) => {
                if self.cancel.is_cancelled() {
                    Err(CheckerError::Cancelled)
                } else {
                    Err(CheckerError::Failed(trap.to_string()))
                }
            }
        }
    }
}

pub(crate) fn contract_out(contract: &TaskContract) -> wit::Contract {
    wit::Contract {
        id: contract.id().to_string(),
        goal: contract.goal().to_owned(),
        checks: contract
            .checks()
            .iter()
            .map(|check| wit::AcceptanceCheck {
                id: check.id().to_string(),
                program: check.program().to_owned(),
                args: check.args().to_vec(),
                timeout_millis: u64::try_from(check.timeout().as_millis()).unwrap_or(u64::MAX),
            })
            .collect(),
        protected: contract
            .protected()
            .iter()
            .map(|pattern| pattern.as_str().to_owned())
            .collect(),
        max_attempts: contract.budget().get(),
    }
}

fn baseline_out(baseline: &Baseline) -> wit::Baseline {
    wit::Baseline {
        files: baseline
            .files()
            .map(|(path, hash)| wit::ProtectedFile {
                path: path.to_owned(),
                sha256: hash.to_string(),
            })
            .collect(),
    }
}

fn baseline_in(baseline: &wit::Baseline) -> Result<Baseline, CheckerError> {
    let files = baseline
        .files
        .iter()
        .map(|file| {
            ContentHash::parse(&file.sha256)
                .map(|hash| (file.path.clone(), hash))
                .ok_or_else(|| {
                    CheckerError::Failed(format!("the checker's digest for `{}` is not a SHA-256", file.path))
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Baseline::new(files))
}

fn check_id(raw: String) -> Result<CheckId, CheckerError> {
    CheckId::new(raw).map_err(|error| CheckerError::Failed(error.to_string()))
}

fn verdict_in(verdict: wit::Verdict) -> Result<ContractVerdict, CheckerError> {
    Ok(match verdict {
        wit::Verdict::Met(passed) => ContractVerdict::Met {
            passed: passed.into_iter().map(check_id).collect::<Result<_, _>>()?,
        },
        wit::Verdict::Unmet(reports) => ContractVerdict::Unmet {
            reports: reports
                .into_iter()
                .map(|report| {
                    let outcome = match report.outcome {
                        wit::CheckOutcome::Passed => CheckOutcome::Passed,
                        wit::CheckOutcome::Failed(failed) => CheckOutcome::Failed {
                            code: failed.code,
                            tail: failed.tail,
                        },
                        wit::CheckOutcome::TimedOut(tail) => CheckOutcome::TimedOut { tail },
                        wit::CheckOutcome::Unavailable(reason) => CheckOutcome::Unavailable { reason },
                    };
                    Ok(CheckReport::new(check_id(report.id)?, outcome))
                })
                .collect::<Result<_, CheckerError>>()?,
        },
        wit::Verdict::Tampered(changes) => ContractVerdict::Tampered {
            changes: changes
                .into_iter()
                .map(|change| {
                    PathChange::new(
                        change.path,
                        match change.kind {
                            wit::PathChangeKind::Added => PathChangeKind::Added,
                            wit::PathChangeKind::Modified => PathChangeKind::Modified,
                            wit::PathChangeKind::Removed => PathChangeKind::Removed,
                        },
                    )
                })
                .collect(),
        },
    })
}

fn error_in(error: wit::CheckerError) -> CheckerError {
    match error {
        wit::CheckerError::Failed(reason) => CheckerError::Failed(reason),
        wit::CheckerError::Unreadable(file) => CheckerError::Unreadable {
            path: file.path,
            reason: file.reason,
        },
        wit::CheckerError::Cancelled => CheckerError::Cancelled,
    }
}
