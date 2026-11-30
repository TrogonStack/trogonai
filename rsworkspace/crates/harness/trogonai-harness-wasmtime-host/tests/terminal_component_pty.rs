//! The terminal component running through the production native host on a real PTY.

#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test reads variables the person or harness running it sets to locate artifacts or to opt in; a test binary has no injected environment"
    )
)]

mod support;

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustix::fd::OwnedFd;
use rustix::termios::LocalModes;
use trogonai_harness_host::terminal_session::TerminalSize;
use trogonai_harness_host_native::pty::{self, Pty};
use trogonai_harness_wasmtime_host::{
    HostState, HostStores, NativeCapabilityOptions, NativeTerminal, run_terminal_with_state,
};

const PROCESS_TIMEOUT: Duration = Duration::from_secs(20);
const STARTUP_DIAGNOSTIC_ENV: &str = "TROGONAI_AGENT_TERMINAL_STARTUP_DIAGNOSTIC";

fn drain_available(master: &OwnedFd) -> Vec<u8> {
    let mut collected = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match rustix::io::read(master, &mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                collected.extend_from_slice(&chunk[..count]);
                if collected.len() >= 8192 {
                    break;
                }
            }
            Err(errno)
                if errno == rustix::io::Errno::AGAIN
                    || errno == rustix::io::Errno::WOULDBLOCK
                    || errno == rustix::io::Errno::INTR =>
            {
                break;
            }
            Err(_) => break,
        }
    }
    collected
}

fn startup_report(child: &mut ChildGuard, master: &OwnedFd) -> String {
    let status = child.exited();
    let bytes = drain_available(master);
    child.remember_output(&bytes);
    let start = child.1.len().saturating_sub(2048);
    #[cfg(target_os = "linux")]
    let work = linux_startup_work::report(child.0.id());
    #[cfg(not(target_os = "linux"))]
    let work = "unavailable on this platform";
    format!(
        "try_wait={status:?} last_startup_stage={:?} pty_observed_tail={} host_work={work}",
        child.2,
        String::from_utf8_lossy(&child.1[start..])
    )
}

struct TempHome(PathBuf);

static TEMP_HOME_ORDINAL: AtomicU64 = AtomicU64::new(0);

impl TempHome {
    fn create() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the system clock is after 1970")
            .as_nanos();
        let ordinal = TEMP_HOME_ORDINAL.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "trogonai-wasmtime-terminal-pty-{}-{stamp}-{ordinal}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("the test home can be created");
        Self(path.canonicalize().expect("the test home was just created"))
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ChildGuard(Child, Vec<u8>, Option<String>);

impl ChildGuard {
    fn remember_output(&mut self, bytes: &[u8]) {
        self.1.extend_from_slice(bytes);
        for line in self.1.split(|byte| *byte == b'\n') {
            if line.starts_with(b"trogonai-terminal-startup ") {
                self.2 = Some(String::from_utf8_lossy(&line[..line.len().min(256)]).into_owned());
            }
        }
        let excess = self.1.len().saturating_sub(8192);
        self.1.drain(..excess);
    }

    fn exited(&mut self) -> Option<std::process::ExitStatus> {
        self.0.try_wait().expect("the child can be polled")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.exited().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn write_master(master: &OwnedFd, bytes: &[u8]) {
    let mut offset = 0;
    while offset < bytes.len() {
        match rustix::io::write(master, &bytes[offset..]) {
            Ok(count) => offset += count,
            Err(rustix::io::Errno::INTR) => {}
            Err(errno) if errno == rustix::io::Errno::AGAIN || errno == rustix::io::Errno::WOULDBLOCK => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("writing to the PTY failed: {error}"),
        }
    }
}

fn read_until(master: &OwnedFd, within: Duration, done: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    let deadline = Instant::now() + within;
    let mut collected = Vec::new();
    let mut chunk = [0_u8; 4096];
    while Instant::now() < deadline && !done(&collected) {
        match rustix::io::read(master, &mut chunk) {
            Ok(0) => break,
            Ok(count) => collected.extend_from_slice(&chunk[..count]),
            Err(errno) if errno == rustix::io::Errno::AGAIN || errno == rustix::io::Errno::WOULDBLOCK => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
    collected
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn wait_for_raw_mode(probe: &OwnedFd, child: &mut ChildGuard, master: &OwnedFd) -> bool {
    let deadline = Instant::now() + PROCESS_TIMEOUT;
    while Instant::now() < deadline {
        child.remember_output(&drain_available(master));
        if rustix::termios::tcgetattr(probe).is_ok_and(|attrs| !attrs.local_modes.contains(LocalModes::ICANON)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn wait_for_exit_while_draining(child: &mut ChildGuard, master: &OwnedFd) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + PROCESS_TIMEOUT;
    let mut chunk = [0_u8; 4096];
    while Instant::now() < deadline {
        if let Some(status) = child.exited() {
            return Some(status);
        }
        match rustix::io::read(master, &mut chunk) {
            Ok(count) => child.remember_output(&chunk[..count]),
            Err(errno) if errno == rustix::io::Errno::AGAIN || errno == rustix::io::Errno::WOULDBLOCK => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {}
        }
    }
    None
}

fn pty_read_is_terminal_end(result: Result<usize, rustix::io::Errno>) -> bool {
    match result {
        Ok(0) => true,
        #[cfg(target_os = "linux")]
        Err(rustix::io::Errno::IO) => true,
        _ => false,
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_retained_component_slave_prevents_hangup_until_its_last_reference_is_closed() {
    let Pty { master, slave } = pty::open_pty().expect("this host supports PTYs");
    let probe = rustix::io::dup(&slave).expect("the test can retain a slave reference");
    drop(slave);
    let mut chunk = [0_u8; 1];
    let held = rustix::io::read(&master, &mut chunk);
    assert_eq!(held, Err(rustix::io::Errno::AGAIN));
    assert!(!pty_read_is_terminal_end(held));
    drop(probe);
    assert!(
        wait_for_eof(&master),
        "the PTY master did not reach EIO or EOF after the last slave reference closed"
    );
    assert!(!pty_read_is_terminal_end(Err(rustix::io::Errno::BADF)));
}

fn wait_for_eof(master: &OwnedFd) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut chunk = [0_u8; 4096];
    while Instant::now() < deadline {
        let read = rustix::io::read(master, &mut chunk);
        if pty_read_is_terminal_end(read) {
            return true;
        }
        match read {
            Ok(_) => {}
            Err(errno) if errno == rustix::io::Errno::AGAIN || errno == rustix::io::Errno::WOULDBLOCK => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return false,
        }
    }
    false
}

fn spawn_host(component: &std::path::Path, home: &TempHome, slave: OwnedFd, configuration: Option<&str>) -> ChildGuard {
    let stdin = rustix::io::dup(&slave).expect("the PTY slave can be duplicated");
    let stdout = rustix::io::dup(&slave).expect("the PTY slave can be duplicated");
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogonai-harness-wasmtime-host"));
    command.args([
        "terminal",
        component.to_str().expect("the component path is UTF-8"),
        "--native",
        "--session-store",
        "memory",
        "--oauth-store",
        "memory",
        "--config-store",
        "memory",
        "--prompt-history",
        "memory",
        "--result-store",
        "memory",
    ]);
    if let Some(configuration) = configuration {
        command.args(["--configuration", configuration]);
    }
    let child = command
        .env("HOME", &home.0)
        .env("TERM", "xterm-256color")
        .env(STARTUP_DIAGNOSTIC_ENV, "1")
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(slave))
        .spawn()
        .expect("the component host can be spawned");
    ChildGuard(child, Vec::new(), None)
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built"
)]
#[test]
fn terminal_component_cooperates_with_the_native_host_over_a_real_pty() {
    let Some(component) = support::required_component("trogonai-term.wasm") else {
        return;
    };
    let home = TempHome::create();
    let Pty { master, slave } = pty::open_pty().expect("this host supports PTYs");
    pty::resize_fd(&slave, TerminalSize::new(24, 80)).expect("the PTY can be sized");
    let probe = rustix::io::dup(&slave).expect("the PTY slave can be retained for inspection");
    let original = rustix::termios::tcgetattr(&probe).expect("the PTY has terminal attributes");
    let mut child = spawn_host(&component, &home, slave, None);

    if !wait_for_raw_mode(&probe, &mut child, &master) {
        panic!(
            "the component never asked the production host to enter raw mode; {}",
            startup_report(&mut child, &master)
        );
    }
    read_until(&master, Duration::from_millis(800), |_| false);

    const MARKER: &[u8] = b"wasm-terminal-pty-input";
    write_master(&master, MARKER);
    let painted = read_until(&master, Duration::from_secs(5), |bytes| contains(bytes, MARKER));
    assert!(
        contains(&painted, MARKER),
        "input did not reach a component-rendered frame: {:?}",
        String::from_utf8_lossy(&painted)
    );

    write_master(&master, &[0x03]);
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        child.exited().is_none(),
        "the first Ctrl-C exited instead of cancelling the active draft"
    );
    let cancelled = read_until(&master, Duration::from_secs(5), |bytes| !bytes.is_empty());
    assert!(!cancelled.is_empty(), "cancellation did not repaint the terminal");

    read_until(&master, Duration::from_millis(300), |_| false);
    pty::resize_fd(&master, TerminalSize::new(50, 132)).expect("the PTY can be resized");
    let resized = read_until(&master, Duration::from_secs(5), |bytes| !bytes.is_empty());
    assert!(!resized.is_empty(), "resize did not produce a new component frame");

    write_master(&master, &[0x04]);
    let status = wait_for_exit_while_draining(&mut child, &master)
        .expect("Ctrl-D on an empty draft should end the component host");
    assert!(status.success(), "the component host exited with {status}");

    let restored = rustix::termios::tcgetattr(&probe).expect("the PTY remains inspectable");
    assert_eq!(restored.local_modes, original.local_modes);
    assert_eq!(restored.input_modes, original.input_modes);
    assert_eq!(restored.control_modes, original.control_modes);

    drop(probe);
    assert!(
        wait_for_eof(&master),
        "the PTY master did not reach EOF after the component host exited"
    );
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built"
)]
#[test]
fn terminal_component_leaves_the_terminal_cooked_when_startup_fails() {
    let Some(component) = support::required_component("trogonai-term.wasm") else {
        return;
    };
    let home = TempHome::create();
    let Pty { master, slave } = pty::open_pty().expect("this host supports PTYs");
    let probe = rustix::io::dup(&slave).expect("the PTY slave can be retained for inspection");
    let original = rustix::termios::tcgetattr(&probe).expect("the PTY has terminal attributes");
    let mut child = spawn_host(&component, &home, slave, Some("not-json"));

    let status = wait_for_exit_while_draining(&mut child, &master).unwrap_or_else(|| {
        panic!(
            "invalid startup configuration should stop the component host; {}",
            startup_report(&mut child, &master)
        )
    });
    assert!(!status.success(), "invalid startup configuration was accepted");
    eprintln!("invalid startup: {}", startup_report(&mut child, &master));

    let after = rustix::termios::tcgetattr(&probe).expect("the PTY remains inspectable");
    assert_eq!(after.local_modes, original.local_modes);
    assert_eq!(after.input_modes, original.input_modes);
    assert_eq!(after.control_modes, original.control_modes);
}

const INTERRUPTION_HELPER: &str = "TROGONAI_AGENT_TERMINAL_INTERRUPTION_HELPER";
const INTERRUPTION_SENTINEL: &str = "TROGONAI_AGENT_TERMINAL_INTERRUPTION_SENTINEL";

fn run_interruption_helper() {
    let component = PathBuf::from(std::env::var_os(INTERRUPTION_HELPER).expect("the helper receives a component path"));
    let sentinel = PathBuf::from(std::env::var_os(INTERRUPTION_SENTINEL).expect("the helper receives a sentinel path"));
    let capabilities = NativeCapabilityOptions::default().with_terminal(Arc::new(NativeTerminal::new()));
    let state = HostState::native(HostStores::in_memory(), capabilities);
    let interruption = state.interruption();
    let watcher = std::thread::spawn(move || {
        let deadline = Instant::now() + PROCESS_TIMEOUT;
        while !sentinel.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        interruption.interrupt();
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the helper runtime can start");
    let error = runtime
        .block_on(run_terminal_with_state(component, state, None))
        .expect_err("the host interruption should stop the terminal guest");
    watcher.join().expect("the interruption watcher did not panic");
    assert!(
        format!("{error:#}").contains("the host interrupted the guest"),
        "unexpected interruption error: {error:#}"
    );
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built"
)]
#[test]
fn terminal_component_restores_the_terminal_after_host_interruption() {
    if std::env::var_os(INTERRUPTION_HELPER).is_some() {
        run_interruption_helper();
        return;
    }

    let Some(component) = support::required_component("trogonai-term.wasm") else {
        return;
    };
    let home = TempHome::create();
    let sentinel = home.0.join("interrupt");
    let Pty { master, slave } = pty::open_pty().expect("this host supports PTYs");
    pty::resize_fd(&slave, TerminalSize::new(24, 80)).expect("the PTY can be sized");
    let probe = rustix::io::dup(&slave).expect("the PTY slave can be retained for inspection");
    let original = rustix::termios::tcgetattr(&probe).expect("the PTY has terminal attributes");
    let stdin = rustix::io::dup(&slave).expect("the PTY slave can be duplicated");
    let stdout = rustix::io::dup(&slave).expect("the PTY slave can be duplicated");
    let mut child = ChildGuard(
        Command::new(std::env::current_exe().expect("the test executable has a path"))
            .args([
                "--exact",
                "terminal_component_restores_the_terminal_after_host_interruption",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(INTERRUPTION_HELPER, &component)
            .env(INTERRUPTION_SENTINEL, &sentinel)
            .env(STARTUP_DIAGNOSTIC_ENV, "1")
            .env("HOME", &home.0)
            .env("TERM", "xterm-256color")
            .stdin(Stdio::from(stdin))
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(slave))
            .spawn()
            .expect("the interruption helper can be spawned"),
        Vec::new(),
        None,
    );

    if !wait_for_raw_mode(&probe, &mut child, &master) {
        panic!(
            "the component never asked the production host to enter raw mode; {}",
            startup_report(&mut child, &master)
        );
    }
    std::fs::write(&sentinel, []).expect("the interruption sentinel can be created");
    let status = wait_for_exit_while_draining(&mut child, &master).expect("the interrupted component host should exit");
    assert!(status.success(), "the interruption helper exited with {status}");

    let restored = rustix::termios::tcgetattr(&probe).expect("the PTY remains inspectable");
    assert_eq!(restored.local_modes, original.local_modes);
    assert_eq!(restored.input_modes, original.input_modes);
    assert_eq!(restored.control_modes, original.control_modes);
}

#[cfg(target_os = "linux")]
mod linux_startup_work {
    use std::collections::BTreeMap;
    use std::io::Read;
    use std::path::{Component, Path};

    const TASK_LIMIT: usize = 32;
    const CGROUP_LIMIT: usize = 8;

    #[derive(Debug, PartialEq)]
    struct ProcessWork {
        state: char,
        user_ticks: u64,
        system_ticks: u64,
        threads: u64,
    }

    fn read_bounded(path: &Path, limit: usize) -> Option<String> {
        let file = std::fs::File::open(path).ok()?;
        let mut bytes = Vec::new();
        file.take((limit + 1) as u64).read_to_end(&mut bytes).ok()?;
        if bytes.len() > limit {
            return None;
        }
        String::from_utf8(bytes).ok()
    }

    fn process_work(stat: &str) -> Option<ProcessWork> {
        let (_, fields) = stat.rsplit_once(") ")?;
        let fields: Vec<_> = fields.split_ascii_whitespace().take(18).collect();
        let state = fields.first()?.chars().next()?;
        if fields.first()?.len() != 1 || !state.is_ascii_alphabetic() {
            return None;
        }
        Some(ProcessWork {
            state,
            user_ticks: fields.get(11)?.parse().ok()?,
            system_ticks: fields.get(12)?.parse().ok()?,
            threads: fields.get(17)?.parse().ok()?,
        })
    }

    fn quota_report(text: Option<String>) -> String {
        let Some(text) = text else {
            return "unavailable".to_owned();
        };
        let fields: Vec<_> = text.split_ascii_whitespace().collect();
        let [quota, period] = fields.as_slice() else {
            return "unavailable".to_owned();
        };
        let Ok(period) = period.parse::<u64>() else {
            return "unavailable".to_owned();
        };
        if period == 0 {
            return "unavailable".to_owned();
        }
        if *quota == "max" {
            format!("unlimited period_usec={period}")
        } else if let Ok(quota) = quota.parse::<u64>() {
            if quota == 0 {
                return "unavailable".to_owned();
            }
            format!("quota_usec={quota} period_usec={period}")
        } else {
            "unavailable".to_owned()
        }
    }

    fn cumulative_cpu_stat(text: Option<String>) -> Option<BTreeMap<&'static str, u64>> {
        let text = text?;
        let mut counters = BTreeMap::new();
        for line in text.lines() {
            let mut fields = line.split_ascii_whitespace();
            let key = match fields.next()? {
                "usage_usec" => "usage_usec",
                "user_usec" => "user_usec",
                "system_usec" => "system_usec",
                "nr_periods" => "nr_periods",
                "nr_throttled" => "nr_throttled",
                "throttled_usec" => "throttled_usec",
                _ => continue,
            };
            let value = fields.next()?.parse::<u64>().ok()?;
            if fields.next().is_some() {
                return None;
            }
            counters.insert(key, value);
        }
        (!counters.is_empty()).then_some(counters)
    }

    fn cgroup_report(process: &Path) -> String {
        let Some(cgroups) = read_bounded(&process.join("cgroup"), 4096) else {
            return "unavailable".to_owned();
        };
        let Some(group) = cgroups.lines().find_map(|line| line.strip_prefix("0::")) else {
            return "unavailable".to_owned();
        };
        if !group.starts_with('/')
            || Path::new(group)
                .components()
                .any(|part| !matches!(part, Component::RootDir | Component::Normal(_)))
        {
            return "unavailable".to_owned();
        }
        let root = Path::new("/sys/fs/cgroup");
        let mut directory = root.join(group.trim_start_matches('/'));
        let mut reports = Vec::new();
        for depth in 0..CGROUP_LIMIT {
            let quota = quota_report(read_bounded(&directory.join("cpu.max"), 128));
            let counters = cumulative_cpu_stat(read_bounded(&directory.join("cpu.stat"), 4096));
            reports.push(format!(
                "ancestor_depth={depth} {quota} cumulative_cpu_stat={counters:?}"
            ));
            if directory == root || !directory.pop() {
                break;
            }
        }
        format!("{reports:?}")
    }

    pub(super) fn report(pid: u32) -> String {
        let process = Path::new("/proc").join(pid.to_string());
        let work = read_bounded(&process.join("stat"), 4096).and_then(|stat| process_work(&stat));
        let process_report = work.map(|work| {
            format!(
                "state={} user_ticks={} system_ticks={} threads={}",
                work.state, work.user_ticks, work.system_ticks, work.threads
            )
        });
        let mut states = BTreeMap::new();
        let mut wait_channels = BTreeMap::new();
        let mut sampled = 0;
        let mut unreadable = 0;
        let mut task_limit_reached = false;
        let tasks_available = if let Ok(entries) = std::fs::read_dir(process.join("task")) {
            for (index, entry) in entries.take(TASK_LIMIT + 1).enumerate() {
                if index == TASK_LIMIT {
                    task_limit_reached = true;
                    break;
                }
                let Ok(entry) = entry else {
                    unreadable += 1;
                    continue;
                };
                if let Some(work) = read_bounded(&entry.path().join("stat"), 4096).and_then(|stat| process_work(&stat))
                {
                    *states.entry(work.state).or_insert(0) += 1;
                    sampled += 1;
                } else {
                    unreadable += 1;
                }
                if let Some(channel) = read_bounded(&entry.path().join("wchan"), 64) {
                    let channel = channel.trim();
                    if !channel.is_empty() && channel.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
                        *wait_channels.entry(channel.to_owned()).or_insert(0) += 1;
                    }
                }
            }
            true
        } else {
            false
        };
        let test_parallelism = std::thread::available_parallelism().ok().map(usize::from);
        let cgroups = cgroup_report(&process);
        format!(
            "process={process_report:?} test_available_parallelism={test_parallelism:?} tasks_available={tasks_available} sampled_tasks={sampled} unreadable_tasks={unreadable} task_limit_reached={task_limit_reached} task_states={states:?} wait_channels={wait_channels:?} cgroups={cgroups}"
        )
    }

    #[test]
    fn startup_work_uses_an_owned_process_without_exposing_its_command() {
        struct Child(std::process::Child);
        impl Drop for Child {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        struct ProbeDirectory(std::path::PathBuf);
        impl Drop for ProbeDirectory {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("trogonai-startup-probe-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let directory = ProbeDirectory(directory);
        // The kernel keeps at most 15 bytes of a process name (TASK_COMM_LEN less
        // its terminator), so a longer name would never appear whole in `stat`.
        let command = directory.0.join("trogonai-probe");
        std::os::unix::fs::symlink("/bin/sleep", &command).unwrap();
        let child = Child(std::process::Command::new(&command).arg("5").spawn().unwrap());
        let process = Path::new("/proc").join(child.0.id().to_string());
        let stat = read_bounded(&process.join("stat"), 4096).unwrap();
        assert!(stat.contains("(trogonai-probe)"));
        let output = report(child.0.id());
        assert!(output.contains("process=Some("), "{output}");
        assert!(output.contains("tasks_available=true"), "{output}");
        assert!(!output.contains("trogonai-probe"));
        assert!(!output.contains("/proc/"));
        assert!(!output.contains("/sys/fs/cgroup"));
    }

    #[test]
    fn missing_or_malformed_cpu_quota_is_unavailable() {
        assert_eq!(quota_report(None), "unavailable");
        assert_eq!(quota_report(Some("invalid 100000".to_owned())), "unavailable");
        assert_eq!(
            quota_report(Some("max 100000".to_owned())),
            "unlimited period_usec=100000"
        );
        assert_eq!(
            quota_report(Some("200000 100000".to_owned())),
            "quota_usec=200000 period_usec=100000"
        );
    }
}
