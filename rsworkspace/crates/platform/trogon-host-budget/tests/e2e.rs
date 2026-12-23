#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Drives the real binary: a daemon plus several `run` clients.

use std::io::{BufRead as _, Write as _};
use std::os::unix::{fs::PermissionsExt as _, process::CommandExt as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use trogon_std::env::{ReadEnv as _, SystemEnv};

/// Absolute, so clients started in another directory still find it: Bazel hands the
/// test a path relative to its runfiles.
fn bin() -> PathBuf {
    std::path::absolute(env!("CARGO_BIN_EXE_trogon-host-budget")).unwrap()
}

struct Daemon {
    child: Child,
    dir: tempfile::TempDir,
}

impl Daemon {
    fn start(args: &[&str]) -> Self {
        Self::start_exe(&bin(), args)
    }

    fn start_exe(exe: &Path, args: &[&str]) -> Self {
        let dir = tempfile::Builder::new().prefix("hb").tempdir_in("/tmp").unwrap();
        let child = Self::spawn(exe, &dir, args);
        Self { child, dir }
    }

    fn spawn(exe: &Path, dir: &tempfile::TempDir, args: &[&str]) -> Child {
        let sock = dir.path().join("s");
        let log = dir.path().join("leases.jsonl");
        let child = Command::new(exe)
            .arg("--socket")
            .arg(&sock)
            .arg("serve")
            .arg("--log")
            .arg(&log)
            .args(["--tick-ms", "50"])
            .args(isolation_override())
            .args(host_readings(dir.path(), args))
            .args(args)
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // The socket file appears at bind, a moment before the daemon listens.
        wait_until(Duration::from_secs(5), || {
            std::os::unix::net::UnixStream::connect(&sock).is_ok()
        });
        child
    }

    /// Kills the daemon the way a crash would.
    #[cfg(target_os = "linux")]
    fn crash(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    /// Starts a new daemon on the socket of one that crashed.
    #[cfg(target_os = "linux")]
    fn respawn(&mut self, args: &[&str]) {
        self.child = Self::spawn(&bin(), &self.dir, args);
    }

    fn sock(&self) -> PathBuf {
        self.dir.path().join("s")
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(bin());
        c.arg("--socket").arg(self.sock());
        c
    }

    fn run(&self, flags: &[&str], argv: &[&str]) -> Child {
        self.cmd()
            .arg("run")
            .args(flags)
            .arg("--")
            .args(argv)
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    fn status(&self) -> serde_json::Value {
        let out = self.cmd().arg("status").output().unwrap();
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn wait_for_lease(&self) {
        wait_until(Duration::from_secs(5), || {
            !self.status()["leases"].as_array().unwrap().is_empty()
        });
    }

    /// Waits for the first lease's command to start; returns its pid.
    fn wait_for_pid(&self) -> i32 {
        let mut pid = None;
        wait_until(Duration::from_secs(5), || {
            pid = self.status()["leases"][0]["pid"].as_i64();
            pid.is_some()
        });
        pid.unwrap() as i32
    }

    fn log(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.dir.path().join("leases.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `HOSTBUDGET_TEST_ISOLATION=supervisor` runs the suite against another Linux backend.
fn isolation() -> Option<String> {
    SystemEnv.var("HOSTBUDGET_TEST_ISOLATION").ok()
}

/// Stand-ins for the host's free memory and memory pressure, for each reading a test does not set
/// itself. The daemon holds the queue when the host runs short, so reading the real host would make
/// a test's timing depend on what else the machine is running.
fn host_readings(dir: &Path, args: &[&str]) -> Vec<String> {
    let mut flags = Vec::new();
    for (flag, file, idle) in [
        ("--available-from", "available", "1000000"),
        ("--pressure-from", "pressure", "0"),
    ] {
        if !args.contains(&flag) {
            let path = dir.join(file);
            std::fs::write(&path, idle).unwrap();
            flags.extend([flag.to_owned(), path.to_str().unwrap().to_owned()]);
        }
    }
    flags
}

fn isolation_override() -> Vec<String> {
    isolation().map(|v| vec!["--isolation".into(), v]).unwrap_or_default()
}

fn wait_until(limit: Duration, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < limit, "condition not met within {limit:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

#[test]
fn never_hands_out_more_cpu_than_it_has() {
    let d = Daemon::start(&["--lane", "all=slots", "--cpu", "4", "--mem-mb", "1000"]);
    let start = Instant::now();
    let kids: Vec<_> = (0..6).map(|_| d.run(&["--cpu", "2"], &["sleep", "0.4"])).collect();
    for mut k in kids {
        assert!(k.wait().unwrap().success());
    }
    // 6 jobs, 2 at a time, 0.4 s each: at least 3 rounds.
    assert!(start.elapsed() >= Duration::from_millis(1200), "{:?}", start.elapsed());

    // A client exits only after the daemon released and logged its lease.
    let log = d.log();
    assert_eq!(log.len(), 6);
    let mut edges: Vec<(f64, i64)> = log
        .iter()
        .flat_map(|l| {
            let cpu = l["cpu"].as_i64().unwrap();
            [
                (l["granted_at"].as_f64().unwrap(), cpu),
                (l["released_at"].as_f64().unwrap(), -cpu),
            ]
        })
        .collect();
    // Releases sort before grants at the same instant.
    edges.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let peak = edges.iter().scan(0, |c, e| {
        *c += e.1;
        Some(*c)
    });
    assert_eq!(peak.max(), Some(4));
}

#[test]
fn a_killed_client_frees_its_budget_and_its_command() {
    let d = Daemon::start(&["--lane", "all=slots", "--cpu", "4", "--mem-mb", "1000"]);
    let mut holder = d.run(&["--cpu", "4"], &["sleep", "30"]);
    let pid = d.wait_for_pid();
    let mut waiter = d.run(&["--cpu", "4"], &["true"]);
    wait_until(Duration::from_secs(5), || {
        d.status()["queued"].as_array().unwrap().len() == 1
    });

    holder.kill().unwrap(); // SIGKILL: the client gets no chance to clean up
    holder.wait().unwrap();

    let start = Instant::now();
    assert!(waiter.wait().unwrap().success());
    assert!(start.elapsed() < Duration::from_secs(3));
    wait_until(Duration::from_secs(3), || !alive(pid));
    let log = d.log();
    assert_eq!(log.iter().filter(|l| l["clean"] == false).count(), 1);
}

/// Killed before its command attaches, the client leaves a launcher that cannot reach
/// it and ends at once, often before the daemon reads the client's EOF. The lease
/// still counts as the client's loss.
#[test]
fn a_client_killed_before_its_command_attaches_is_logged_unclean() {
    let d = Daemon::start(&["--lane", "all=slots", "--cpu", "4", "--mem-mb", "1000"]);
    for round in 1..=50 {
        let mut client = d.run(&[], &["sleep", "30"]);
        d.wait_for_pid();
        client.kill().unwrap();
        client.wait().unwrap();
        let mut log = Vec::new();
        wait_until(Duration::from_secs(5), || {
            log = d.log();
            log.len() == round
        });
        assert_eq!(log[round - 1]["clean"], false, "round {round}");
    }
}

#[test]
fn a_second_holder_of_a_work_key_is_refused() {
    let d = Daemon::start(&["--lane", "all=slots", "--cpu", "4", "--mem-mb", "1000"]);
    let mut first = d.run(&["--key", "issue-42"], &["sleep", "1"]);
    d.wait_for_lease();
    let second = d.run(&["--key", "issue-42"], &["true"]).wait().unwrap();
    assert_eq!(second.code(), Some(75));
    assert!(first.wait().unwrap().success());
    assert!(d.run(&["--key", "issue-42"], &["true"]).wait().unwrap().success());
}

#[test]
fn work_waits_for_the_os_to_free_memory() {
    let dir = tempfile::tempdir().unwrap();
    let avail = dir.path().join("avail");
    std::fs::write(&avail, "1000").unwrap();
    let d = Daemon::start(&[
        "--lane",
        "all=slots",
        "--cpu",
        "8",
        "--mem-mb",
        "100000",
        "--reserve-mb",
        "0",
        "--available-from",
        avail.to_str().unwrap(),
    ]);
    let mut running = d.run(&["--cpu", "1", "--mem-mb", "500"], &["sleep", "10"]);
    d.wait_for_lease();

    let mut big = d.run(&["--cpu", "1", "--mem-mb", "3000"], &["true"]);
    std::thread::sleep(Duration::from_millis(300));
    assert!(big.try_wait().unwrap().is_none(), "3 GB job started with 1 GB free");
    assert_eq!(d.status()["queued"].as_array().unwrap().len(), 1);

    std::fs::write(&avail, "5000").unwrap();
    let start = Instant::now();
    assert!(big.wait().unwrap().success());
    assert!(start.elapsed() < Duration::from_secs(2));
    running.kill().unwrap();
    running.wait().unwrap();
}

fn fake_target(root: &Path, checkout: &str) -> PathBuf {
    let t = root.join(checkout).join("target");
    std::fs::create_dir_all(t.join("debug")).unwrap();
    std::fs::write(t.join("CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55").unwrap();
    std::fs::write(t.join("debug/blob"), vec![0u8; 1 << 20]).unwrap();
    t
}

#[test]
fn gc_spares_the_checkout_a_lease_is_working_in() {
    let d = Daemon::start(&["--lane", "all=slots", "--cpu", "4", "--mem-mb", "1000"]);
    let root = tempfile::tempdir().unwrap();
    let busy = fake_target(root.path(), "wt-busy");
    let idle = fake_target(root.path(), "wt-idle");

    let mut lease = d
        .cmd()
        .current_dir(root.path().join("wt-busy"))
        .args(["run", "--", "sleep", "10"])
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    d.wait_for_lease();

    let out = d
        .cmd()
        .args(["gc", "--max-total-gb", "0", "--apply", "--root"])
        .arg(root.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(busy.exists(), "deleted a target dir under a live lease");
    assert!(!idle.exists());
    lease.kill().unwrap();
    lease.wait().unwrap();
}

#[test]
fn command_keeps_stdio_environment_directory_and_exit_code() {
    let d = Daemon::start(&["--lane", "all=slots", "--cpu", "2"]);
    let mut cmd = d.cmd();
    // Set the caller's mask independently of the daemon.
    unsafe {
        cmd.pre_exec(|| {
            libc::umask(0o077);
            Ok(())
        });
    }
    let mut proc = cmd
        .current_dir(d.dir.path()).env("HB_TEST_VALUE","caller")
        .args(["run","--cpu","2","--","sh","-c",
            "read line; printf '%s/%s/%s' \"$line\" \"$HB_TEST_VALUE\" \"$CARGO_BUILD_JOBS\"; echo ok > marker; echo err >&2; exit 23"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    writeln!(proc.stdin.take().unwrap(), "input").unwrap();
    let output = proc.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(23),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"input/caller/2");
    assert!(String::from_utf8_lossy(&output.stderr).contains("err"));
    assert_eq!(
        std::fs::metadata(d.dir.path().join("marker"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[cfg(target_os = "linux")]
#[test]
fn released_budget_means_detached_descendants_are_gone() {
    let d = Daemon::start(&["--lane", "all=slots", "--cpu", "1"]);
    let mut holder = d
        .cmd()
        .current_dir(d.dir.path())
        .args([
            "run",
            "--",
            "sh",
            "-c",
            "setsid sh -c 'echo $$ > detached; exec sleep 30' & wait",
        ])
        .spawn()
        .unwrap();
    let marker = d.dir.path().join("detached");
    let mut pid = None;
    wait_until(Duration::from_secs(5), || {
        pid = std::fs::read_to_string(&marker)
            .ok()
            .and_then(|s| s.trim().parse().ok());
        pid.is_some()
    });
    let mut next = d.run(&[], &["true"]);
    wait_until(Duration::from_secs(5), || {
        d.status()["queued"].as_array().unwrap().len() == 1
    });
    holder.kill().unwrap();
    holder.wait().unwrap();
    wait_until(Duration::from_secs(3), || next.try_wait().unwrap().is_some());
    assert!(next.wait().unwrap().success());
    assert!(!alive(pid.unwrap()), "detached child outlived its lease");
}

#[test]
fn a_pool_lane_shares_one_jobserver_instead_of_reserving_cpu() {
    let d = Daemon::start(&["--lane", "all=pool:3"]);
    // Three 2-cpu leases on a 3-token host all run at once: each lease costs one slot
    // (its implicit job) and the pool shares the rest.
    let mut kids: Vec<_> = (0..3).map(|_| d.run(&["--cpu", "2"], &["sleep", "1"])).collect();
    wait_until(Duration::from_secs(5), || {
        d.status()["leases"].as_array().unwrap().len() == 3
    });
    for k in &mut kids {
        assert!(k.wait().unwrap().success());
    }
    let out = d
        .cmd()
        .args([
            "run",
            "--",
            "sh",
            "-c",
            "printf '%s|%s' \"$CARGO_MAKEFLAGS\" \"${CARGO_BUILD_JOBS-unset}\"",
        ])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let (flags, jobs) = text.split_once('|').unwrap();
    assert!(flags.starts_with("-j --jobserver-auth=fifo:"), "{flags}");
    assert_eq!(jobs, "unset", "cargo must take its parallelism from the pool");
}

#[test]
fn small_work_takes_the_small_pool_while_big_builds_hold_every_slot() {
    let d = Daemon::start(&["--cpu", "4", "--lane", "big=slots,min-cpu=4", "--lane", "small=pool:2"]);
    let mut big = d.run(&["--cpu", "4"], &["sleep", "2"]);
    d.wait_for_lease();
    let env = |cpu: &str| {
        let out = d
            .cmd()
            .args(["run", "--cpu", cpu, "--", "sh", "-c"])
            .arg("printf '%s|%s' \"${CARGO_MAKEFLAGS-unset}\" \"${CARGO_BUILD_JOBS-unset}\"")
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let started = Instant::now();
    let small = env("2");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "small work waited for the big build"
    );
    let (flags, jobs) = small.split_once('|').unwrap();
    assert!(flags.starts_with("-j --jobserver-auth=fifo:"), "{flags}");
    assert_eq!(jobs, "unset");
    assert!(big.wait().unwrap().success());
    assert_eq!(env("4"), "unset|4", "big builds get reserved slots");
}

#[test]
fn memory_pressure_holds_new_work_until_it_eases() {
    let dir = tempfile::tempdir().unwrap();
    let psi = dir.path().join("psi");
    std::fs::write(&psi, "55.0").unwrap();
    let d = Daemon::start(&[
        "--lane",
        "all=slots",
        "--cpu",
        "8",
        "--pressure-from",
        psi.to_str().unwrap(),
    ]);
    let mut first = d.run(&[], &["sleep", "10"]);
    d.wait_for_lease(); // an idle host always admits its first lease
    let mut second = d.run(&[], &["true"]);
    std::thread::sleep(Duration::from_millis(300));
    assert!(second.try_wait().unwrap().is_none(), "admitted under 55% memory stall");
    std::fs::write(&psi, "0.5").unwrap();
    assert!(second.wait().unwrap().success());
    first.kill().unwrap();
    first.wait().unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn cgroup_lease_gets_memory_high_and_logs_its_peak() {
    if isolation().is_some_and(|v| v != "cgroup") || !systemd_scopes_work() {
        return;
    }
    let d = Daemon::start(&[
        "--lane",
        "all=slots",
        "--cpu",
        "1",
        "--isolation",
        "cgroup",
        "--memory-high",
    ]);
    let mut lease = d.run(
        &["--mem-mb", "300"],
        &["sh", "-c", "head -c 50000000 /dev/zero | tail -c 1 >/dev/null; sleep 1"],
    );
    let cgroup = lease_cgroup(&d);
    let high = std::fs::read_to_string(cgroup.join("memory.high")).unwrap();
    assert_eq!(high.trim(), (300u64 << 20).to_string());
    assert!(lease.wait().unwrap().success());
    // The budget comes back once the scope is empty; systemd removes the empty
    // scope's directory a moment later.
    assert!(!populated(&cgroup), "a process outlived its lease");
    assert!(d.log()[0]["peak_rss_mb"].as_u64().unwrap() > 0);
}

#[cfg(target_os = "linux")]
#[test]
fn a_restarted_daemon_stops_the_commands_nobody_reclaims() {
    if isolation().is_some_and(|v| v != "cgroup") || !systemd_scopes_work() {
        return;
    }
    let args = ["--lane", "all=slots", "--cpu", "1", "--isolation", "cgroup"];
    let mut d = Daemon::start(&args);
    // Another daemon's command, on its own socket, must survive the restart.
    let other = Daemon::start(&args);
    let dir = tempfile::tempdir().unwrap();
    let started = dir.path().join("started");
    let script = format!("touch {}; exec sleep 300", started.display());
    let mut orphan = d.run(&[], &["sh", "-c", &script]);
    let mut bystander = other.run(&[], &["sleep", "300"]);
    let (cgroup, kept) = (lease_cgroup(&d), lease_cgroup(&other));
    // Running, not just launched: a launcher that never got its stdio has nothing to run.
    wait_until(Duration::from_secs(5), || started.exists());

    // The client dies with the daemon, so nobody takes its command back.
    d.crash();
    orphan.kill().unwrap();
    orphan.wait().unwrap();
    d.respawn(&[&args[..], &["--reclaim-grace-ms", "2000"]].concat());
    assert!(
        populated(&cgroup),
        "stopped a command before its client could reclaim it"
    );
    wait_until(Duration::from_secs(10), || !populated(&cgroup));
    assert!(populated(&kept), "stopped another daemon's command");
    assert!(d.status()["leases"].as_array().unwrap().is_empty());
    bystander.kill().unwrap();
    bystander.wait().unwrap();
}

/// A planned restart, such as an upgrade, must not fail the builds in flight: each
/// client takes its command back from the new daemon and still learns how it ended.
#[cfg(target_os = "linux")]
#[test]
fn a_client_takes_its_command_back_from_a_restarted_daemon() {
    if isolation().is_some_and(|v| v != "cgroup") || !systemd_scopes_work() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let go = dir.path().join("go");
    let args = ["--lane", "all=slots", "--cpu", "2", "--isolation", "cgroup"];
    let mut d = Daemon::start(&args);
    let (one, two) = (dir.path().join("one"), dir.path().join("two"));
    let wait_then_exit = format!(
        "touch {}; while [ ! -e {} ]; do sleep 0.05; done; exit 7",
        one.display(),
        go.display()
    );
    let mut exits = d.run(&["--cpu", "1"], &["sh", "-c", &wait_then_exit]);
    let trap = format!(
        "trap 'exit 9' TERM; touch {}; while :; do sleep 0.05; done",
        two.display()
    );
    let mut stopped = d.run(&["--cpu", "1"], &["sh", "-c", &trap]);
    wait_until(Duration::from_secs(5), || one.exists() && two.exists());

    d.crash();
    // Long enough that only reclaiming both ends the grace period in time.
    d.respawn(&[&args[..], &["--reclaim-grace-ms", "60000"]].concat());
    wait_until(Duration::from_secs(10), || {
        d.status()["leases"].as_array().unwrap().len() == 2
    });
    let mut after = d.run(&["--cpu", "1"], &["true"]);
    std::fs::write(&go, "").unwrap();
    assert_eq!(exits.wait().unwrap().code(), Some(7), "lost the command's exit code");
    wait_until(Duration::from_secs(10), || after.try_wait().unwrap().is_some());
    assert!(after.wait().unwrap().success());

    // Signals still reach the command through the new daemon.
    unsafe { libc::kill(stopped.id() as i32, libc::SIGTERM) };
    assert_eq!(stopped.wait().unwrap().code(), Some(9));
    wait_until(Duration::from_secs(5), || {
        d.status()["leases"].as_array().unwrap().is_empty()
    });
}

/// A process that already runs, such as a harness executing wasm in itself, holds a
/// lease for itself: the daemon measures that one process, queued work waits on what it
/// holds, and closing the connection gives the lease back.
#[test]
fn a_running_process_holds_a_lease_for_itself_until_it_lets_go() {
    let dir = tempfile::tempdir().unwrap();
    let avail = dir.path().join("avail");
    std::fs::write(&avail, "10000").unwrap();
    let d = Daemon::start(&[
        "--lane",
        "all=slots",
        "--cpu",
        "8",
        "--mem-mb",
        "100000",
        "--reserve-mb",
        "0",
        "--available-from",
        avail.to_str().unwrap(),
    ]);
    let mut holder = std::os::unix::net::UnixStream::connect(d.sock()).unwrap();
    holder
        .write_all(b"{\"op\":\"hold\",\"cpu\":0,\"mem_mb\":4000,\"key\":null,\"cwd\":\"/\",\"label\":\"harness\"}\n")
        .unwrap();
    let mut reply = String::new();
    std::io::BufReader::new(&holder).read_line(&mut reply).unwrap();
    assert!(reply.contains("\"granted\""), "{reply}");

    // The holder's own memory is what the daemon measures.
    let ballast = vec![1u8; 300 << 20];
    let me = u64::from(std::process::id());
    let mut use_mb = 0;
    wait_until(Duration::from_secs(5), || {
        let status = d.status();
        let lease = &status["leases"][0];
        use_mb = lease["rss_mb"].as_u64().unwrap_or(0);
        lease["pid"].as_u64() == Some(me) && use_mb >= 280
    });
    assert!(use_mb < 1000, "the holder measured as {use_mb} MB");

    // 10 GB free less the held lease's unused 3.7 GB leaves too little for 7 GB.
    let mut big = d.run(&["--cpu", "1", "--mem-mb", "7000"], &["true"]);
    std::thread::sleep(Duration::from_millis(300));
    assert!(big.try_wait().unwrap().is_none(), "7 GB started beside the held lease");
    drop(holder);
    assert!(big.wait().unwrap().success());
    assert!(d.status()["leases"].as_array().unwrap().is_empty());
    assert_eq!(ballast.len(), 300 << 20);
}

/// A directory on disk for tests that must not write to a tmpfs. Cargo names one at compile
/// time; Bazel has no such directory when it compiles, and points `TMPDIR` at its
/// on-disk `TEST_TMPDIR` when the test runs.
#[cfg(target_os = "linux")]
fn on_disk_tmpdir() -> PathBuf {
    option_env!("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// A build writes a lot of file cache into its target dir. The OS already counts that
/// cache as free, so the lease must not also count it as memory it has used.
#[cfg(target_os = "linux")]
#[test]
fn file_cache_a_lease_writes_is_not_counted_as_its_use() {
    if isolation().is_some_and(|v| v != "cgroup") || !systemd_scopes_work() {
        return;
    }
    let d = Daemon::start(&["--lane", "all=slots", "--cpu", "1", "--isolation", "cgroup"]);
    // On disk, not a tmpfs: tmpfs pages are shared memory, which does use the host's memory.
    let dir = tempfile::tempdir_in(on_disk_tmpdir()).unwrap();
    let file = dir.path().join("out");
    let file = file.to_str().expect("the temp dir path is UTF-8");
    let script = r#"head -c 300000000 /dev/zero > "$1"; touch "$1.done"; sleep 30"#;
    let mut lease = d.run(&["--mem-mb", "1000"], &["sh", "-c", script, "sh", file]);
    let cgroup = lease_cgroup(&d);
    wait_until(Duration::from_secs(10), || dir.path().join("out.done").exists());
    let cache_mb = std::fs::read_to_string(cgroup.join("memory.current"))
        .unwrap()
        .trim()
        .parse::<u64>()
        .unwrap()
        >> 20;
    // The daemon samples every 50 ms: let several samples pass since the write ended,
    // so the reading below cannot be one taken before it.
    std::thread::sleep(Duration::from_millis(300));
    let use_mb = d.status()["leases"][0]["rss_mb"].as_u64();
    lease.kill().unwrap();
    lease.wait().unwrap();
    assert!(cache_mb >= 200, "the write left only {cache_mb} MB in the scope");
    let use_mb = use_mb.expect("the lease has a use reading");
    assert!(use_mb < 100, "{use_mb} MB of file cache counted as the lease's use");
}

/// The cgroup of the daemon's first lease, once its scope exists.
#[cfg(target_os = "linux")]
fn lease_cgroup(d: &Daemon) -> PathBuf {
    let mut cgroup = None;
    wait_until(Duration::from_secs(5), || {
        cgroup = d.status()["leases"][0]["cgroup"].as_str().map(PathBuf::from);
        cgroup.is_some()
    });
    cgroup.unwrap()
}

/// Whether a scope's cgroup still has a process in it; systemd removes an empty scope's
/// directory a moment after it empties.
#[cfg(target_os = "linux")]
fn populated(cgroup: &Path) -> bool {
    std::fs::read_to_string(cgroup.join("cgroup.events")).is_ok_and(|e| e.lines().any(|l| l == "populated 1"))
}

/// A sandbox without the user's systemd bus (Bazel clears the environment) has no
/// scopes to test; the daemon falls back to the supervisor there too.
#[cfg(target_os = "linux")]
fn systemd_scopes_work() -> bool {
    let works = Command::new("systemd-run")
        .args(["--user", "--scope", "--quiet", "--collect", "--", "true"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !works {
        eprintln!("skipped: systemd-run --user does not work here");
    }
    works
}

#[cfg(target_os = "linux")]
#[test]
fn leases_still_start_after_the_daemon_binary_is_deleted() {
    // A build cache pruning the target dir deleted a running daemon's binary.
    let copy = tempfile::tempdir().unwrap();
    let exe = copy.path().join("host-budget");
    std::fs::copy(bin(), &exe).unwrap();
    let d = Daemon::start_exe(&exe, &["--lane", "all=slots", "--cpu", "2"]);
    std::fs::remove_file(&exe).unwrap();
    let status = d.run(&["--cpu", "1"], &["true"]).wait().unwrap();
    assert!(status.success(), "lease after deletion: {status}");
}

/// A stand-in build tool named `make` that prints the lease it runs under.
fn fake_make(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let make = dir.join("make");
    std::fs::write(
        &make,
        "#!/bin/sh\necho \"lease=$HOSTBUDGET_LEASE cpu=$HOSTBUDGET_CPU\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&make, std::fs::Permissions::from_mode(0o755)).unwrap();
    make
}

#[test]
fn a_run_without_sizes_takes_its_kind_default_within_the_daemon() {
    let d = Daemon::start(&["--lane", "all=slots", "--cpu", "4"]);
    let make = fake_make(&d.dir.path().join("real"));
    // A cold build asks for 8 CPUs, held to the daemon's 4; other work asks for 1.
    let build = d.cmd().args(["run", "--"]).arg(&make).output().unwrap();
    assert!(
        String::from_utf8_lossy(&build.stdout).ends_with(" cpu=4\n"),
        "{build:?}"
    );
    let light = d
        .cmd()
        .args(["run", "--", "sh", "-c", "echo $HOSTBUDGET_CPU"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&light.stdout), "1\n");
    let labels: Vec<String> = d
        .log()
        .iter()
        .map(|l| l["label"].as_str().unwrap().to_owned())
        .collect();
    assert!(labels[0].starts_with("cold "), "{labels:?}");
    assert!(labels[1].starts_with("light "), "{labels:?}");
}

#[test]
fn the_shim_leases_builds_and_steps_aside_otherwise() {
    let d = Daemon::start(&["--lane", "all=slots", "--cpu", "4"]);
    let shims = d.dir.path().join("shims");
    let real = d.dir.path().join("real");
    std::fs::create_dir(&shims).unwrap();
    std::os::unix::fs::symlink(bin(), shims.join("make")).unwrap();
    fake_make(&real);
    let path = format!("{}:{}:/usr/bin:/bin", shims.display(), real.display());
    let make = |socket: &Path, lease: Option<&str>| {
        let mut c = Command::new(shims.join("make"));
        c.env("PATH", &path)
            .env("HOSTBUDGET_SOCKET", socket)
            .env_remove("HOSTBUDGET_LEASE");
        if let Some(lease) = lease {
            c.env("HOSTBUDGET_LEASE", lease);
        }
        let out = c.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        (
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };

    let (out, _) = make(&d.sock(), None);
    let lease = out.strip_prefix("lease=").and_then(|r| r.split(' ').next());
    assert!(lease.is_some_and(|id| id.parse::<u64>().is_ok()), "managed: {out}");
    assert!(out.ends_with(" cpu=4\n"), "managed: {out}");

    let (out, _) = make(&d.sock(), Some("41"));
    assert_eq!(out, "lease=41 cpu=\n", "a command inside a lease runs directly");

    let (out, err) = make(&d.dir.path().join("nobody"), None);
    assert_eq!(out, "lease= cpu=\n");
    assert!(err.contains("unmanaged"), "{err}");

    assert_eq!(d.log().len(), 1, "only the managed run took a lease");
}

#[test]
fn startup_refuses_a_second_daemon_and_a_path_that_is_not_a_socket() {
    let d = Daemon::start(&[]);
    let serve = |sock: &Path| {
        Command::new(bin())
            .arg("--socket")
            .arg(sock)
            .arg("serve")
            .args(isolation_override())
            .output()
            .unwrap()
    };
    let second = serve(&d.sock());
    assert!(!second.status.success());
    assert!(
        String::from_utf8_lossy(&second.stderr).contains("another daemon holds"),
        "{second:?}"
    );
    assert!(
        std::os::unix::net::UnixStream::connect(d.sock()).is_ok(),
        "the first daemon keeps its socket"
    );

    let file = d.dir.path().join("notes");
    std::fs::write(&file, "keep me").unwrap();
    let out = serve(&file);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("is not a socket"),
        "{out:?}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep me");
}

#[test]
fn gc_refuses_a_negative_limit() {
    let root = tempfile::tempdir().unwrap();
    let out = Command::new(bin())
        .args(["gc", "--ignore-leases", "--apply", "--max-total-gb=-1", "--root"])
        .arg(root.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not negative"), "{out:?}");
}
