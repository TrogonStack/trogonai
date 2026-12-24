#![cfg_attr(
    any(test, feature = "test-support", feature = "tls-test-support"),
    allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)
)]

//! Zero-cost abstractions over `std` for TrogonStack projects.
//!
//! # Quick Start
//!
//! | Concern | Trait(s) | Production | Test |
//! |---------|----------|------------|------|
//! | CLI args | [`ParseArgs`] | `CliArgs`** | `FixedArgs`* |
//! | JSON serialization | [`JsonSerialize`] | [`StdJsonSerialize`] | `FailNextSerialize`* |
//! | Directories | [`HomeDir`], [`ConfigDir`], [`CacheDir`], [`DataDir`], [`DataLocalDir`], [`StateDir`] | [`SystemDirs`] | `FixedDirs`* |
//! | Env vars | [`ReadEnv`] | [`SystemEnv`] | `InMemoryEnv`* |
//! | Filesystem | [`ReadFile`], [`WriteFile`], [`ExistsFile`], [`CreateDirAll`], [`OpenAppendFile`] | [`SystemFs`] | `MemFs`* |
//! | Time (monotonic) | [`GetNow`], [`GetElapsed`] | [`SystemClock`] | `MockClock`* |
//! | Time (wall clock) | [`EpochClock`] | [`SystemClock`] | `FixedEpochClock`* |
//! | `tracing` events | n/a | n/a | `CapturedEvents`* |
//! | Containers run with `docker` | n/a | n/a | `DockerContainer`* |
//!
//! *Available with `#[cfg(test)]` or the `"test-support"` feature.
//!
//! # Thread Safety
//!
//! Production types ([`SystemDirs`], [`SystemEnv`], [`SystemFs`], [`SystemClock`])
//! are zero-sized and trivially `Send + Sync`.
//!
//! | Test type | Backing | `Send + Sync` |
//! |-----------|---------|---------------|
//! | `FixedDirs` | `HashMap` | Yes |
//! | `MemFs` | `Arc<Mutex<HashMap>>` | Yes |
//! | `InMemoryEnv` | `RefCell<HashMap>` | No |
//! | `MockClock` | `Arc<Mutex<…>>` | Yes |
//!
//! If you need `Send + Sync` test doubles (e.g. `#[tokio::test]` with
//! a multi-threaded runtime), wrap the `RefCell`-based types behind
//! your own `Mutex`, or contribute thread-safe variants.

pub mod args;
#[cfg(any(test, feature = "test-support"))]
pub mod container_fixture;
pub mod dirs;
#[cfg(feature = "docker")]
pub mod docker;
pub mod duration;
pub mod env;
pub mod fs;
pub mod http;
pub mod json;
#[cfg(any(test, feature = "test-support"))]
pub mod log_capture;
pub mod secret_string;
#[cfg(feature = "signal")]
pub mod signal;
#[cfg(feature = "telemetry-http")]
pub mod telemetry;
pub mod time;
#[cfg(feature = "tls")]
pub mod tls;
#[cfg(feature = "uuid")]
pub mod uuid;

#[cfg(feature = "clap")]
pub use args::CliArgs;
#[cfg(any(test, feature = "test-support"))]
pub use args::FixedArgs;
pub use args::ParseArgs;
#[cfg(feature = "clap")]
pub use args::SecretValueParser;
#[cfg(any(test, feature = "test-support"))]
pub use container_fixture::{ContainerFixtureError, DockerContainer, docker_ran, docker_stdout};
pub use dirs::{CacheDir, ConfigDir, DataDir, DataLocalDir, HomeDir, StateDir, SystemDirs};
pub use duration::{NonZeroDuration, ZeroDurationError};
pub use env::{ReadEnv, SystemEnv};
pub use fs::{CreateDirAll, ExistsFile, OpenAppendFile, ReadFile, SystemFs, WriteFile};
pub use http::{ByteSize, HttpBodySizeMax};
#[cfg(any(test, feature = "test-support"))]
pub use json::FailNextSerialize;
pub use json::{JsonSerialize, StdJsonSerialize};
#[cfg(any(test, feature = "test-support"))]
pub use log_capture::{CapturedEvent, CapturedEvents};
pub use secret_string::{EmptySecretError, SecretString};
pub use time::{EpochClock, GetElapsed, GetNow, SystemClock};
#[cfg(feature = "tls")]
pub use tls::{install_default_crypto_provider, post_quantum_preferred_provider};
#[cfg(feature = "uuid")]
pub use uuid::{NowV7, UuidV7Generator};
