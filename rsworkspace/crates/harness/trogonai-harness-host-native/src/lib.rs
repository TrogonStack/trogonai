//! Native operating-system implementations of `trogonai-harness-host` capabilities.
//!
//! Core callers accept capability traits rather than depending on this crate. A binary installs
//! native values at its composition root, while tests can supply the in-memory host. This keeps
//! platform access outside the portable core.
//!
//! [`private_state`] is Unix-only.

#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
// Unsafe code is allowed only where an `#[allow(unsafe_code)]` names why:
// loading precompiled Wasmtime code, and the `pre_exec` hooks of the pty and of
// the exit reaper.
#![deny(unsafe_code)]

pub mod abnormal_exit;
#[cfg(unix)]
pub mod async_standard_input;
pub mod attached_process;
#[cfg(unix)]
pub mod background_process;
mod bounded;
pub mod child_output;
pub mod clock;
#[cfg(unix)]
pub mod control_io;
pub mod current_process;
#[cfg(target_os = "macos")]
pub mod darwin_process_spawn;
pub mod definition_files;
#[cfg(unix)]
pub mod directory;
pub mod durable_journal;
pub mod embedded_component;
pub mod entropy;
pub mod env;
pub mod executable;
pub mod execution;
#[cfg(unix)]
mod exit_reaper;
pub mod file_descriptor_limit;
#[cfg(unix)]
pub mod foreground_child;
#[cfg(unix)]
pub mod foreground_sessions;
#[cfg(unix)]
pub mod foreground_supervisor;
pub mod fs;
pub mod hook_services;
pub mod host_launch;
pub mod http;
mod http_agent;
pub mod http_capture;
pub mod http_pool;
pub mod identity;
#[cfg(unix)]
pub mod job_control;
pub mod keychain;
#[cfg(unix)]
pub mod launcher_tail;
#[cfg(unix)]
pub mod line_socket;
#[cfg(unix)]
pub mod login_shell;
pub mod loopback;
#[cfg(unix)]
pub mod panic_terminal;
#[cfg(unix)]
pub mod private_file;
#[cfg(unix)]
pub mod private_listener;
#[cfg(unix)]
pub mod private_state;
mod scope_admin;
pub use embedded_component::{ComponentCode, EmbeddedComponent, component_engine_config};
pub use execution::DirectExecution;

pub mod contract_approver;
pub mod contract_checker;
pub mod language_services;
pub mod model_call_component;
pub mod otlp_environment;
pub mod otlp_export;
mod process;
#[cfg(unix)]
pub mod process_lineage;
#[cfg(unix)]
pub mod pty;
#[cfg(test)]
mod scratch;
pub mod script_sandbox;
pub mod secrets;
pub mod standard_input;
pub mod standard_output;
#[cfg(unix)]
pub mod terminal_echo;
#[cfg(unix)]
pub mod terminal_input;
#[cfg(unix)]
pub mod terminal_mode;
#[cfg(unix)]
pub mod terminal_output;
#[cfg(unix)]
pub mod terminal_resize;
#[cfg(unix)]
pub mod terminal_session;
#[cfg(unix)]
pub mod terminal_title;
#[cfg(unix)]
pub mod terminal_window;
#[cfg(test)]
mod test_liveness;
pub mod tls_roots;
pub mod trace;
#[cfg(unix)]
mod unix_socket;

#[cfg(unix)]
pub use abnormal_exit::NativeAbnormalExitHandlers;
#[cfg(unix)]
pub use async_standard_input::NativeAsyncStandardInput;
pub use attached_process::NativeProcessAttach;
pub use clock::{BlockingTimer, SystemClock};
pub use current_process::NativeCurrentProcess;
#[cfg(target_os = "macos")]
pub use darwin_process_spawn::{
    InheritedSpawnChild, InheritingSpawnOptions, PREFERRED_INHERITED_FD_TARGET, SpawnStdio, inherited_fd_target,
    spawn_inheriting_fd,
};
#[cfg(unix)]
pub use directory::{NativeDirectory, NativeDirectoryTree};
pub use entropy::SystemEntropy;
pub use env::ProcessEnvironment;
pub use executable::NativeRunningExecutable;
pub use file_descriptor_limit::NativeFileDescriptorLimit;
#[cfg(unix)]
pub use foreground_child::{NativeForegroundChild, NativeForegroundChildren};
#[cfg(unix)]
pub use foreground_sessions::NativeForegroundSessions;
#[cfg(unix)]
pub use foreground_supervisor::{NativeForegroundSupervisor, NativeSupervisedTarget};
pub use fs::NativeFileSystem;
pub use hook_services::{HookComponent, HookLoadError, MultiplexerGrant};
pub use http::NativeHttpTransport;
pub use http_capture::{HttpRecorder, RecordingHttpTransport, ReplayHttpTransport, ScrubPolicy, scrub_recording};
pub use http_pool::{DestroyDisposition, HttpPool};
pub use identity::profile_user;
#[cfg(unix)]
pub use job_control::NativeJobControl;
pub use keychain::{AccountName, Keychain, KeychainError, MAX_OAUTH_SESSION_BYTES, OAUTH_SESSION_SERVICE_NAME};
#[cfg(unix)]
pub use line_socket::NativeLineSocket;
#[cfg(unix)]
pub use login_shell::LoginShellLookup;
pub use loopback::NativeLoopback;
#[cfg(unix)]
pub use private_file::NativePrivateFiles;
#[cfg(unix)]
pub use private_listener::NativePrivateListeners;
#[cfg(unix)]
pub use private_state::{
    NativePrivateDir, NativePrivateFile, NativePrivateRoots, OpenDirError, open_private_dir, open_profile_parent,
};
pub use process::{DEFAULT_POLL_INTERVAL, NativeProcessSpawn};
pub use secrets::{BACKEND_LABEL, DISABLE_VARIABLE, ProfileSecretStore};
pub use standard_input::NativeStandardInput;
#[cfg(unix)]
pub use terminal_input::{KEY_READ_CAPACITY, KeyRead, NativeTerminalInput, read_key_sequence};
#[cfg(unix)]
pub use terminal_output::{NativeTerminalOutput, write_stdout, write_stdout_fmt};
#[cfg(unix)]
pub use terminal_session::{NativeTerminalHandle, NativeTerminalSessions};
#[cfg(unix)]
pub use terminal_title::NativeTerminalTitle;
pub use trace::FileTraceSink;
pub use trogonai_harness_host::{TERMINATION_GRACE, TERMINATION_SETTLE_TIMEOUT, termination_settle_expired};

/// Which backend a binary installs is this one line.
#[must_use]
pub fn platform_secret_store(
    home: trogonai_harness_host::PrivateStore,
    spawn: std::sync::Arc<dyn trogonai_harness_host::ProcessSpawn>,
    env: std::sync::Arc<dyn trogonai_harness_host::Environment>,
    tracer: trogonai_harness_host::Tracer,
) -> Box<dyn trogonai_harness_host::SecretStore> {
    let default_profile =
        trogonai_harness_host::profile_home(env.as_ref()).map(trogonai_harness_types::Profile::in_home);
    if home
        .profile()
        .is_some_and(|profile| Some(profile) != default_profile.as_ref())
    {
        return Box::new(ProfileSecretStore::new(home, env, tracer));
    }
    #[cfg(target_os = "macos")]
    {
        let _ = home;
        Box::new(Keychain::new(spawn, env, tracer))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = spawn;
        Box::new(ProfileSecretStore::new(home, env, tracer))
    }
}

#[cfg(test)]
mod platform_secret_store_tests;
