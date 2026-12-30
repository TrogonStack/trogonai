#![cfg_attr(
    any(test, feature = "test-support"),
    allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)
)]

//! # trogon-nats
//!
//! Shared NATS infrastructure for TrogonStack applications.
//!
//! This crate provides:
//! - Per-operation NATS client traits for testability (zero-cost via monomorphization)
//! - Connection management with automatic reconnection
//! - Messaging utilities with retry/flush policies
//! - OpenTelemetry trace context propagation
//! - Mock NATS clients for testing (with `test-support` feature)
//!
//! ## Example
//!
//! ```rust,no_run
//! use trogon_nats::{NatsConfig, connect};
//! use trogon_std::env::SystemEnv;
//! use std::time::Duration;
//!
//! #[tokio::main]
//! async fn main() {
//!     let config = NatsConfig::from_env(&SystemEnv);
//!     let client = connect(&config, Duration::from_secs(10)).await.expect("Failed to connect");
//! }
//! ```
//!
//! ## Zero-Cost Abstraction
//!
//! Use generics for zero-cost abstraction:
//!
//! ```rust,no_run
//! use trogon_nats::{RequestClient, PublishClient};
//!
//! // Depend only on the operations you need
//! pub struct MyService<N: RequestClient + PublishClient> {
//!     nats: N,
//! }
//! ```

pub mod auth;
pub mod client;
pub mod connect;
pub mod constants;
pub mod credential_value;
pub mod jetstream;
pub mod lease;
pub mod messaging;
pub mod nats_token;
pub mod server_info;
pub mod settings;
pub mod subject_conformance;
pub mod subject_token_violation;
pub(crate) mod telemetry;
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "fixture startup and cleanup failures must reach the test runner even without a tracing subscriber"
    )
)]
pub mod test_support;
pub mod tls;
pub(crate) mod token;

#[cfg(any(test, feature = "test-support"))]
pub mod mocks;

pub use async_nats::subject::ToSubject;
pub use auth::{NatsAuth, NatsConfig};
pub use client::{FlushClient, PublishClient, QueueSubscribeClient, RequestClient, SubscribeClient};
pub use connect::{
    ConnectError, connect, connect_once, connect_once_with_inbox_prefix, connect_once_with_reconnect_quarantine,
    connect_or_fail, connect_with_inbox_prefix, redact_server_userinfo,
};
pub use constants::{MAX_SUBJECT_BYTES, MAX_SUBJECT_TOKENS, REQ_ID_HEADER};
pub use credential_value::{CredentialValue, Location, NKeySeed, SettingError};
pub use lease::{
    EnsureLeaderError, IncompatibleLeaseBucketConfigError, LeaderElection, LeaseBucket, LeaseConfigError, LeaseError,
    LeaseKey, LeaseProvisionError, LeaseRenewInterval, LeaseRenewIntervalError, LeaseTiming, LeaseTtl, LeaseTtlError,
    NatsKvLease, NatsKvLeaseConfig, ReleaseLease, RenewLease, TryAcquireLease,
};
pub use messaging::{
    FlushPolicy, NatsError, PublishOperationError, PublishOptions, PublishOptionsBuilder, RetryPolicy,
    build_request_headers, headers_with_trace_context, inject_trace_context, publish, request, request_with_timeout,
};
pub use nats_token::{DottedNatsToken, NatsToken};
pub use server_info::{ServerInfoSource, ServerInfoTimeoutError, wait_for_server_info};
pub use settings::NatsSettings;
pub use subject_conformance::{
    SubjectViolationError, looks_like_request_id, validate_binding_version, validate_no_request_id_tokens,
    validate_published_subject, validate_subject_pattern,
};
pub use subject_token_violation::SubjectTokenViolationError;
pub use tls::{ClientCertificate, IncompleteClientCertificate, NatsTls, TlsMisconfiguration};

#[cfg(any(test, feature = "test-support"))]
pub use mocks::{AdvancedMockNatsClient, MockNatsClient};
