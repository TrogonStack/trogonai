//! Process-level dispatch for hidden terminal helper modes.

use std::path::Path;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::Clock;
use trogonai_harness_host::Environment;
#[cfg(not(unix))]
use trogonai_harness_host::NoTerminalSessions;
use trogonai_harness_host::Tracer;
use trogonai_harness_host::background_process::{
    BackgroundProcessError, BackgroundProcesses, PreparedProcess, SpawnRequest,
};
use trogonai_harness_host::trace::TraceSink;
#[cfg(unix)]
use trogonai_harness_host_native::NativeTerminalSessions;
use trogonai_harness_host_native::background_process::NativeBackgroundProcesses;
use trogonai_harness_host_native::process_lineage::NativeProcessLineage;
use trogonai_harness_host_native::{
    BlockingTimer, FileTraceSink, NativeCurrentProcess, NativeFileDescriptorLimit, NativeFileSystem,
    NativeForegroundChildren, NativePrivateFiles, NativePrivateListeners, NativePrivateRoots, NativeProcessSpawn,
    NativeRunningExecutable, NativeStandardInput, ProcessEnvironment, SystemClock, SystemEntropy,
};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_session::child_store::Mode as CapabilityMode;
use trogonai_harness_terminal::host::{self, Config, HostRuntime};
use trogonai_harness_terminal::native_session::{
    InitRegistryError, RegistrySeams, SupportedHostRegistry, is_control_mode, run_control_marker,
};
use trogonai_harness_terminal::store::{
    CatalogAlwaysAdmits, OpenProfileStoreError, Options, ProfileStore, UnlimitedProfileCapacity,
};
use trogonai_harness_terminal::tmux_session::{
    BackendSeams, CaptureSeams, LauncherSeams, is_capture_mode, is_launcher_mode, run_capture, run_launcher,
};
use trogonai_harness_types::process_token::{ProcessInstanceToken, TokenMatch};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_workspace::PathResolver;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    TmuxCapture,
    TmuxLauncher,
    NativeControl,
    NativeLauncher,
    /// Hidden terminal-host mode selected by [`host::INTERNAL_MODE`].
    TerminalHost,
}

#[must_use]
pub fn selected(args: &[String]) -> Option<Mode> {
    if is_capture_mode(args) {
        Some(Mode::TmuxCapture)
    } else if is_launcher_mode(args) {
        Some(Mode::TmuxLauncher)
    } else if is_control_mode(args) {
        Some(Mode::NativeControl)
    } else if super::launcher::is_requested(args) {
        Some(Mode::NativeLauncher)
    } else if host_mode_requested(args) {
        Some(Mode::TerminalHost)
    } else {
        None
    }
}

fn host_mode_requested(args: &[String]) -> bool {
    let raw: Vec<&str> = args.iter().map(String::as_str).collect();
    host::is_internal_mode_raw(&raw)
}

pub fn run(mode: Mode, args: &[String]) -> Result<(), String> {
    match mode {
        Mode::TmuxCapture => run_tmux_capture(args),
        Mode::TmuxLauncher => run_tmux_launcher(args),
        Mode::NativeControl => run_native_control(args),
        Mode::NativeLauncher => super::launcher::run_process(),
        Mode::TerminalHost => run_terminal_host(),
    }
}

fn run_tmux_capture(args: &[String]) -> Result<(), String> {
    let listeners = NativePrivateListeners::new();
    let mut stdin = NativeStandardInput::new();
    let mut seams = CaptureSeams {
        listeners: &listeners,
        stdin: &mut stdin,
    };
    block_on(run_capture(&mut seams, args)).map_err(|error| error.to_string())
}

fn preflight_profile(environment: &dyn trogonai_harness_host::Environment) -> Result<(), String> {
    if let Some(profile) = trogonai_harness_host::selected_profile(environment).map_err(|error| error.to_string())? {
        let home = trogonai_harness_host::profile_home(environment);
        trogonai_harness_host_native::open_profile_parent(&profile, home.as_ref().map(|home| home.as_path()), false)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn run_tmux_launcher(args: &[String]) -> Result<(), String> {
    let clock = SystemClock::new();
    let environment = ProcessEnvironment;
    preflight_profile(&environment)?;
    let working_directory = std::env::current_dir().map_err(|error| error.to_string())?;
    let tracer = configured_tracer(&clock, &environment, &working_directory);
    let seams_tracer = Arc::new(configured_tracer(&clock, &environment, &working_directory));
    let files = NativeFileSystem::new();
    let private_files = NativePrivateFiles::new();
    let processes = NativeBackgroundProcesses::new(tracer);
    let command_spawn = NativeProcessSpawn::new();
    let listeners = NativePrivateListeners::new();
    let foreground_children = NativeForegroundChildren::new(Arc::clone(&seams_tracer));
    let timer = BlockingTimer;
    let seams = LauncherSeams {
        files: &files,
        private_files: &private_files,
        processes: &processes,
        command_spawn: &command_spawn,
        listeners: &listeners,
        foreground_children: &foreground_children,
        clock: &clock,
        environment: &environment,
        timer: &timer,
        tracer: &seams_tracer,
    };
    block_on(run_launcher(&seams, args)).map_err(|error| error.to_string())
}

fn run_native_control(args: &[String]) -> Result<(), String> {
    let listeners = NativePrivateListeners::new();
    block_on(run_control_marker(&listeners, args)).map_err(|error| error.to_string())
}

/// Builds a real [`SupportedHostRegistry`] and drives [`host::run`].
fn run_terminal_host() -> Result<(), String> {
    if !host::is_supported() {
        return Err("this host cannot run a terminal host".to_owned());
    }
    block_on(run_terminal_host_async())
}

async fn run_terminal_host_async() -> Result<(), String> {
    preflight_profile(&ProcessEnvironment)?;
    // The host process is the whole lifetime of this mode: leak the owned
    // platform state so `SupportedHostRegistry` and `HostRuntime` can share a
    // `'static` borrow graph the same way the terminal crate's own end-to-end
    // tests do. Nothing here is recovered; the process exits when `run` does.
    let roots: &'static NativePrivateRoots = Box::leak(Box::new(NativePrivateRoots));
    let current_process: &'static NativeCurrentProcess = Box::leak(Box::new(NativeCurrentProcess));
    let environment: &'static ProcessEnvironment = Box::leak(Box::new(ProcessEnvironment));
    let files: &'static NativeFileSystem = Box::leak(Box::new(NativeFileSystem::new()));
    let process_lineage: &'static NativeProcessLineage = Box::leak(Box::new(NativeProcessLineage::new()));
    let clock: &'static SystemClock = Box::leak(Box::new(SystemClock::new()));
    // The interactive path builds its own tracer the same way, through `Machine::tracer`, which this mirrors.
    let working_directory = std::env::current_dir().map_err(|error| error.to_string())?;
    let processes: &'static NativeBackgroundProcesses = Box::leak(Box::new(NativeBackgroundProcesses::new(
        configured_tracer(clock, environment, &working_directory),
    )));
    let config_processes = Arc::new(NativeBackgroundProcesses::new(configured_tracer(
        clock,
        environment,
        &working_directory,
    ))) as Arc<dyn BackgroundProcesses>;
    let listeners: &'static NativePrivateListeners = Box::leak(Box::new(NativePrivateListeners::new()));
    let timer: &'static BlockingTimer = Box::leak(Box::new(BlockingTimer));
    let entropy: &'static SystemEntropy =
        Box::leak(Box::new(SystemEntropy::open().map_err(|error| error.to_string())?));
    let running_executable: &'static NativeRunningExecutable = Box::leak(Box::new(NativeRunningExecutable::new()));
    let private_files: &'static NativePrivateFiles = Box::leak(Box::new(NativePrivateFiles::new()));
    let command_spawn: &'static NativeProcessSpawn = Box::leak(Box::new(NativeProcessSpawn::new()));
    let profile_capacity: &'static UnlimitedProfileCapacity = Box::leak(Box::new(UnlimitedProfileCapacity));
    let catalog: &'static CatalogAlwaysAdmits = Box::leak(Box::new(CatalogAlwaysAdmits));
    let file_descriptor_limit: &'static NativeFileDescriptorLimit =
        Box::leak(Box::new(NativeFileDescriptorLimit::new()));
    let tracer: &'static Tracer = Box::leak(Box::new(configured_tracer(clock, environment, &working_directory)));

    #[cfg(unix)]
    let terminal_sessions: &'static NativeTerminalSessions = Box::leak(Box::new(NativeTerminalSessions));
    #[cfg(not(unix))]
    let terminal_sessions: &'static NoTerminalSessions = Box::leak(Box::new(NoTerminalSessions));

    let resolver: &'static PathResolver = Box::leak(Box::new(PathResolver::new(Arc::new(NativeFileSystem::new()))));
    let tracer_arc: &'static Arc<Tracer> = Box::leak(Box::new(Arc::new(configured_tracer(
        clock,
        environment,
        &working_directory,
    ))));
    let tmux: &'static BackendSeams<'static> = Box::leak(Box::new(BackendSeams {
        files,
        private_files,
        processes: command_spawn,
        background_processes: processes,
        roots,
        listeners,
        clock,
        timer,
        environment,
        tracer: tracer_arc,
    }));

    let selected = trogonai_harness_host::selected_profile(environment)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "no profile is selected".to_owned())?;
    let actual_home = trogonai_harness_host::profile_home(environment);
    let parent = trogonai_harness_host_native::open_profile_parent(
        &selected,
        actual_home.as_ref().map(|home| home.as_path()),
        true,
    )
    .map_err(|error| error.to_string())?
    .ok_or_else(|| "profile parent is absent".to_owned())?;
    let parent = trogonai_harness_host::PrivateStore::new(parent)
        .with_profile(&selected)
        .map_err(|error| error.to_string())?;
    let profile = parent
        .child(&parent.profile_directory())
        .await
        .map_err(|error| error.to_string())?;
    for name in ["terminal-sessions", "terminal-transport"] {
        profile
            .child(&trogonai_harness_host::LeafName::new(name).expect("static directory leaf"))
            .await
            .map_err(|error| error.to_string())?;
    }
    let durable_root = selected.root().join("terminal-sessions");
    let transport_root = selected.root().join("terminal-transport");

    let configured_login_shell: Option<&'static Path> =
        trogonai_harness_host_native::LoginShellLookup::new(Arc::new(NativeProcessSpawn::new()))
            .configured()
            .await
            .map(|path| Box::leak(path.into_boxed_path()) as &'static Path);

    let runtime: &'static HostRuntime<'static> = Box::leak(Box::new(HostRuntime::new(
        roots,
        current_process,
        environment,
        files,
        process_lineage,
        processes,
        listeners,
        clock,
        timer,
        entropy,
        file_descriptor_limit,
        tracer,
    )));

    let config = Config::from_environment(config_processes, environment).map_err(|error| error.to_string())?;

    host::run_with(config, runtime, |host, tracker| async move {
        let profile = ProfileStore::open_profile(roots, &selected, Options::default())
            .await
            .map_err(HostRegistryError::Profile)?;
        if let Ok(legacy_root) = trogonai_harness_host::PrivateRoots::open_dir(roots, &durable_root) {
            profile.adopt_legacy_terminals(legacy_root, &durable_root).await;
        }
        let seams = RegistrySeams {
            roots,
            capability_mode: CapabilityMode::Writable,
            configured_login_shell,
            target_os: TargetOs::current(),
            options: Options::default(),
            entropy,
            clock,
            timer,
            profile_capacity,
            files,
            resolver,
            running_executable,
            terminal_sessions,
            tmux,
            host_identity: host.identity().clone(),
            durable_root: durable_root.to_string_lossy().into_owned(),
            transport_root: transport_root.to_string_lossy().into_owned(),
            tracker,
            environment,
            session_driver: runtime,
        };
        let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
        let registry_processes: &'static dyn BackgroundProcesses = if environment
            .var("TROGONAI_AGENT_TERMINAL_TEST_FAIL_PROCESS_TOKEN")
            .is_some()
        {
            Box::leak(Box::new(UncapturableProcessTokens(processes)))
        } else {
            processes
        };
        SupportedHostRegistry::new(seams, profile, catalog, registry_processes, process_lineage, now)
            .await
            .map_err(HostRegistryError::Init)
    })
    .await
    .map_err(|error| error.to_string())
}

/// The host's processes, except that no run can be identified, so a test can
/// reach the start path that has to give up a process it cannot identify.
struct UncapturableProcessTokens(&'static NativeBackgroundProcesses);

impl BackgroundProcesses for UncapturableProcessTokens {
    fn spawn_prepared(&self, request: SpawnRequest<'_>) -> Result<Box<dyn PreparedProcess>, BackgroundProcessError> {
        self.0.spawn_prepared(request)
    }

    fn capture_token(&self, _pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        Err(BackgroundProcessError::failed("process token capture disabled by test"))
    }

    fn match_token(&self, pid: &str, expected: &ProcessInstanceToken) -> TokenMatch {
        self.0.match_token(pid, expected)
    }

    fn signal_process(&self, pid: &str, expected: &ProcessInstanceToken) -> Result<(), BackgroundProcessError> {
        self.0.signal_process(pid, expected)
    }
}

/// Why the terminal host's registry could not be built once it held the
/// host lock.
#[derive(Debug, thiserror::Error)]
enum HostRegistryError {
    #[error(transparent)]
    Profile(OpenProfileStoreError),
    #[error(transparent)]
    Init(InitRegistryError),
}

/// The tracer `TROGONAI_AGENT_TRACE_LOG` and its siblings ask for, read the same way
/// `Machine::tracer` reads them for the interactive path.
///
/// Called once per consumer rather than shared, matching `Machine::tracer`:
/// [`Tracer`] holds no state worth sharing across an open log file, and
/// `FileTraceSink::create` opens in append mode, so reopening it here is
/// idempotent.
fn configured_tracer(clock: &SystemClock, environment: &dyn Environment, working_directory: &Path) -> Tracer {
    Tracer::from_environment(Arc::new(clock.clone()), environment, working_directory, |path| {
        FileTraceSink::create(path)
            .ok()
            .map(|sink| Arc::new(sink) as Arc<dyn TraceSink>)
    })
}

#[cfg(test)]
#[path = "terminal_modes/tests.rs"]
mod terminal_modes_tests;
