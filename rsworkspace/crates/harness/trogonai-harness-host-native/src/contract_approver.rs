//! Approval of model-proposed task contracts by the `contract-approver`
//! WebAssembly component.
//!
//! The model may draft its own contract but never approve it. In a run with no
//! person to ask, a policy decides, and the policy is a component behind the
//! typed `trogonstack:trogonai-contract` interface. Its world imports nothing
//! but the package's own types, and this host links nothing else: a component
//! that asks for any other import does not instantiate, so a policy can read
//! the draft and nothing more.
//!
//! Each review gets a fresh instance on a thread of its own with a short
//! deadline. A trap, a timeout or a component that never compiled is no answer,
//! which the caller treats as a refusal.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use async_trait::async_trait;
use futures_channel::oneshot;
use trogonai_harness_host::{ApprovalDecision, ContractApprover};
use trogonai_harness_types::contract::TaskContract;
use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder, UpdateDeadline};

#[allow(missing_docs)]
mod bindings;

use bindings::exports::trogonstack::trogonai_contract::approver::Decision;
use bindings::{ContractApprover as ApproverWorld, ContractApproverPre};

mod constants;
use constants::{MEMORY_BYTES, REVIEW_DEADLINE, TICK};

/// Why the component could not be prepared.
#[derive(Debug, thiserror::Error)]
pub enum ContractApproverLoadError {
    /// The component file could not be read.
    #[error("could not read the contract-approver component at {path}: {source}")]
    Read {
        /// Where it was looked for.
        path: String,
        /// What reading it said.
        source: std::io::Error,
    },
    /// The engine could not be configured.
    #[error("could not prepare the contract-approver engine: {0}")]
    Engine(String),
}

/// A loaded contract-approver component.
#[derive(Clone)]
pub struct ContractApproverComponent {
    prepared: Arc<Prepared>,
}

struct Prepared {
    engine: Engine,
    bytes: Vec<u8>,
    instance: OnceLock<Result<ContractApproverPre<ApproverState>, String>>,
}

impl Prepared {
    fn instance(&self) -> &Result<ContractApproverPre<ApproverState>, String> {
        self.instance.get_or_init(|| compile(&self.engine, &self.bytes))
    }
}

impl std::fmt::Debug for ContractApproverComponent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ContractApproverComponent")
            .field("compiled", &self.prepared.instance.get().is_some())
            .finish_non_exhaustive()
    }
}

impl ContractApproverComponent {
    /// The component at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`ContractApproverLoadError`] when the file cannot be read or
    /// the engine cannot be configured.
    pub fn from_file(path: &Path) -> Result<Self, ContractApproverLoadError> {
        let bytes = std::fs::read(path).map_err(|source| ContractApproverLoadError::Read {
            path: path.display().to_string(),
            source,
        })?;
        Self::from_bytes(bytes)
    }

    /// The component in `bytes`, compiled in the background.
    ///
    /// # Errors
    ///
    /// Returns [`ContractApproverLoadError::Engine`] when the engine cannot be
    /// configured.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, ContractApproverLoadError> {
        let mut config = Config::new();
        config.wasm_component_model_async(true);
        config.epoch_interruption(true);
        let engine = Engine::new(&config).map_err(|error| ContractApproverLoadError::Engine(error.to_string()))?;
        let prepared = Arc::new(Prepared {
            engine,
            bytes,
            instance: OnceLock::new(),
        });
        let compiling = Arc::clone(&prepared);
        let _ = std::thread::Builder::new()
            .name("trogonai-approver-compile".to_owned())
            .spawn(move || {
                let _ = compiling.instance();
            });
        Ok(Self { prepared })
    }

    /// Whether the component compiled and links against this host's imports,
    /// waiting for the compile if it is still running.
    ///
    /// # Errors
    ///
    /// Returns why it could not be prepared, such as an import this host does
    /// not offer.
    pub fn ready(&self) -> Result<(), String> {
        self.prepared.instance().as_ref().map(|_| ()).map_err(Clone::clone)
    }

    /// The approver this component serves.
    #[must_use]
    pub fn approver(&self) -> Arc<dyn ContractApprover> {
        Arc::new(WasmContractApprover {
            prepared: Arc::clone(&self.prepared),
        })
    }
}

fn compile(engine: &Engine, bytes: &[u8]) -> Result<ContractApproverPre<ApproverState>, String> {
    let component = Component::new(engine, bytes).map_err(|error| error.to_string())?;
    let mut linker = Linker::<ApproverState>::new(engine);
    // The only import a policy is offered. Anything else it names stays
    // unresolved, so instantiate_pre refuses the component.
    crate::contract_checker::bindings::trogonstack::trogonai_contract::types::add_to_linker::<
        ApproverState,
        HasSelf<ApproverState>,
    >(&mut linker, |state| state)
    .map_err(|error| error.to_string())?;
    let pre = linker.instantiate_pre(&component).map_err(|error| error.to_string())?;
    ContractApproverPre::new(pre).map_err(|error| error.to_string())
}

struct ApproverState {
    limits: StoreLimits,
    deadline: Instant,
}

impl crate::contract_checker::bindings::trogonstack::trogonai_contract::types::Host for ApproverState {}

struct WasmContractApprover {
    prepared: Arc<Prepared>,
}

#[async_trait(?Send)]
impl ContractApprover for WasmContractApprover {
    async fn review(&self, draft: &TaskContract) -> Option<ApprovalDecision> {
        let prepared = Arc::clone(&self.prepared);
        let contract = crate::contract_checker::contract_out(draft);
        let (answer, receiver) = oneshot::channel();
        std::thread::Builder::new()
            .name("trogonai-approver-review".to_owned())
            .spawn(move || {
                let _ = answer.send(review_on_this_thread(&prepared, contract));
            })
            .ok()?;
        receiver.await.ok().flatten()
    }
}

fn review_on_this_thread(
    prepared: &Prepared,
    contract: crate::contract_checker::bindings::trogonstack::trogonai_contract::types::Contract,
) -> Option<ApprovalDecision> {
    let pre = prepared.instance().as_ref().ok()?.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .ok()?;
    let ticking = Arc::new(AtomicBool::new(true));
    let ticker = {
        let engine = prepared.engine.clone();
        let ticking = Arc::clone(&ticking);
        std::thread::Builder::new()
            .name("trogonai-approver-epoch".to_owned())
            .spawn(move || {
                while ticking.load(Ordering::Relaxed) {
                    std::thread::sleep(TICK);
                    engine.increment_epoch();
                }
            })
            .ok()
    };
    let decided = runtime.block_on(async {
        let mut store = Store::new(
            &prepared.engine,
            ApproverState {
                limits: StoreLimitsBuilder::new()
                    .memory_size(MEMORY_BYTES)
                    .instances(4)
                    .tables(4)
                    .memories(2)
                    .build(),
                deadline: Instant::now() + REVIEW_DEADLINE,
            },
        );
        store.limiter(|state| &mut state.limits);
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(|store| {
            if Instant::now() >= store.data().deadline {
                return Err(wasmtime::Error::msg("the contract approver exceeded its deadline"));
            }
            Ok(UpdateDeadline::Yield(1))
        });
        let guest: ApproverWorld = pre.instantiate_async(&mut store).await.ok()?;
        store
            .run_concurrent(async |accessor| {
                guest
                    .trogonstack_trogonai_contract_approver()
                    .call_review(accessor, contract)
                    .await
            })
            .await
            .and_then(|called| called)
            .ok()
    });
    ticking.store(false, Ordering::Relaxed);
    if let Some(ticker) = ticker {
        let _ = ticker.join();
    }
    Some(match decided? {
        Decision::Approve => ApprovalDecision::Approve,
        Decision::Deny(reason) => ApprovalDecision::Deny { reason },
    })
}
