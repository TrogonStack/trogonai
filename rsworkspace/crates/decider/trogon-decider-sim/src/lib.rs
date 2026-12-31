//! In-memory wasmtime host for Trogon decider WASM components.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the host owns the sessions it instantiates and a session is typed with the host it runs against"
    )
)]

mod host;
mod import_check;
pub mod ir;
mod scenario;
mod session;

#[cfg(feature = "test-support")]
pub mod fixture;

#[cfg(feature = "test-support")]
pub mod native;

#[cfg(feature = "test-support")]
pub mod parity;

#[cfg(feature = "test-support")]
pub use fixture::SimFixture;

pub use host::{SimError, SimHost, SimInstance};
pub use import_check::{ImportCheckError, assert_zero_imports};
pub use ir::{
    BudgetOverrides, ScenarioIr, ScenarioRun, ScenarioStep, StepExpectation, StepOutcome, StreamIdResolution,
    WireCommandDiagnostic, WireEnvelope,
};
#[cfg(feature = "test-support")]
pub use native::{
    NativeDecideError, NativeDeciderBundle, NativeRunError, decode_native_command, native_decide, native_evolve_one,
};
#[cfg(feature = "test-support")]
pub use parity::{ParityError, assert_parity};
pub use scenario::{GuestCommandDiagnostic, ScenarioError, SimScenario};
pub use session::SimSession;
#[cfg(feature = "test-support")]
pub use trogon_decider_guest_sdk::ReplayError;
pub use trogon_decider_wasm_runtime::{ModuleName, ModuleNameError, WasmEngineConfig, WasmEngineError};
pub use trogon_decider_wit::host::{EvolveError, SnapshotRestoreError};
