//! Native Credential Broker runtime.
//!
//! The broker acquires provider access for one admitted trusted-executor
//! invocation. Acquisition and custody operation state are pure decider folds
//! over JetStream event streams; KV holds only the restore fence. Material
//! selection, provider HTTP effects, connector administration and KSM stay
//! behind typed ports, and a missing prerequisite fails closed.

pub mod acquisition;
pub mod admission;
pub mod codec;
pub mod custody;
pub mod custody_admission;
mod custody_bridge;
pub mod custody_runtime;
pub mod endpoint;
pub mod executor_authority;
pub mod ports;
pub mod runtime;
pub mod startup;
pub mod store;

pub use acquisition::AcquisitionState;
pub use custody::CustodyOperationState;
pub use custody_bridge::CommittedCustody;
pub use custody_runtime::CustodyRuntime;
pub use endpoint::TransportReplyPublisher;
pub use runtime::BrokerRuntime;
pub use startup::{BrokerStartupError, NativeBroker, NativeBrokerPorts, prepare};
#[cfg(feature = "connector-authority")]
pub use startup::{NativeStoredOAuthInputs, NativeStoredOAuthStartupInputs, SessionSeriesOperatorError};
pub use store::{BrokerStoreConfig, BrokerStores, RestoreFence};
