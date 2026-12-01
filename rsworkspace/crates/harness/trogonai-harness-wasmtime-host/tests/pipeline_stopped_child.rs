//! Public native captured-process and pipeline acceptance for stopped process state.

#![cfg(unix)]

use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_executor::block_on;
use futures_util::StreamExt as _;
use trogonai_harness_host::background_process::BackgroundProcesses as _;
use trogonai_harness_host::{
    CancelToken, Command, ExitStatus, OutputCompleteness, Pipeline, PipelineEvent, PipelineSpawn, ProcessError,
    ProcessSpawn,
};
use trogonai_harness_host_native::NativeProcessSpawn;
use trogonai_harness_host_native::background_process::NativeBackgroundProcesses;
use trogonai_harness_types::process_token::{ProcessInstanceToken, TokenMatch};

struct OwnedStoppedChild {
    pid: String,
    token: ProcessInstanceToken,
    force: CancelToken,
    done: Option<mpsc::Sender<()>>,
    watchdog: Option<thread::JoinHandle<()>>,
}

impl OwnedStoppedChild {
    fn observe(pid: String, force: CancelToken) -> Self {
        let processes = NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled());
        let token = processes.capture_token(&pid).expect("the gated child is still running");
        let (done, wait) = mpsc::channel();
        let watched_pid = pid.clone();
        let watched_token = token.clone();
        let watched_force = force.clone();
        let watchdog = thread::spawn(move || {
            if matches!(
                wait.recv_timeout(Duration::from_secs(5)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                let processes = NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled());
                if processes.match_token(&watched_pid, &watched_token) == TokenMatch::Matched {
                    watched_force.cancel();
                    let _ = processes.signal_process(&watched_pid, &watched_token);
                }
            }
        });
        Self {
            pid,
            token,
            force,
            done: Some(done),
            watchdog: Some(watchdog),
        }
    }
}

impl Drop for OwnedStoppedChild {
    fn drop(&mut self) {
        self.force.cancel();
        let processes = NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled());
        if processes.match_token(&self.pid, &self.token) == TokenMatch::Matched {
            let _ = processes.signal_process(&self.pid, &self.token);
        }
        if let Some(done) = self.done.take() {
            let _ = done.send(());
        }
        if let Some(watchdog) = self.watchdog.take() {
            let _ = watchdog.join();
        }
    }
}

#[test]
fn a_stopped_pipeline_child_is_not_reported_as_natural_completion() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(4)
        .expect("the native crate is inside the product root")
        .join(".trogonai/analysis/native-pipeline-stop-profiles")
        .join(format!(
            "{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos()
        ));
    std::fs::create_dir_all(&root).expect("the isolated fixture is writable");
    let pid_file = root.join("child.pid.internal.trogonai.md");
    let release_file = root.join("release.internal.trogonai.md");
    let force = CancelToken::new();
    let window = Duration::from_secs(3);
    let stage = Command::new("/bin/sh")
        .arg("-c")
        .arg("printf '%s\\n' \"$$\" > \"$1\"; while [ ! -f \"$2\" ]; do :; done; kill -STOP \"$$\"; printf 'unexpected-resume\\n'")
        .arg("pipeline-stopped-child")
        .arg(pid_file.display().to_string())
        .arg(release_file.display().to_string());
    let spawn = NativeProcessSpawn::new();
    let mut events = block_on(spawn.start(Pipeline::of(vec![stage]).within(window).killed_by(force.clone())))
        .expect("the actual native pipeline starts");
    let startup_deadline = Instant::now() + Duration::from_secs(1);
    let pid = loop {
        if let Some(pid) = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
        {
            break pid.to_string();
        }
        assert!(
            Instant::now() < startup_deadline,
            "the actual child must announce its PID"
        );
        thread::sleep(Duration::from_millis(5));
    };
    let owned = OwnedStoppedChild::observe(pid, force);
    std::fs::write(&release_file, b"go").expect("the identified child may now stop");
    let terminal = block_on(async {
        while let Some(event) = events.next().await {
            match event {
                Ok(PipelineEvent::Wrote { .. }) => {}
                terminal => return terminal,
            }
        }
        panic!("the native pipeline must publish a terminal outcome");
    });
    assert!(
        matches!(&terminal, Err(ProcessError::Timeout(actual)) if *actual == window),
        "a stopped child is live until the actual deadline, not natural completion: {terminal:?}"
    );
    assert_eq!(
        NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled()).match_token(&owned.pid, &owned.token),
        TokenMatch::Missing,
        "the timed-out actual child must be reaped"
    );
}

#[test]
fn a_stopped_unbounded_captured_process_resumes_and_keeps_its_output() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(4)
        .expect("the native crate is inside the product root")
        .join(".trogonai/analysis/native-process-stop-resume-profiles")
        .join(format!(
            "{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos()
        ));
    std::fs::create_dir_all(&root).expect("the isolated fixture is writable");
    let pid_file = root.join("child.pid.internal.trogonai.md");
    let release_file = root.join("release.internal.trogonai.md");
    let command = Command::new("/bin/sh")
        .arg("-c")
        .arg("printf '%s\\n' \"$$\" > \"$1\"; while [ ! -f \"$2\" ]; do /bin/sleep 0.005; done; (/bin/sleep 0.3; kill -CONT \"$$\") & helper=$!; kill -STOP \"$$\"; wait \"$helper\"; printf 'resumed-output\\n'")
        .arg("unbounded-captured-stop-resume")
        .arg(pid_file.display().to_string())
        .arg(release_file.display().to_string());
    let (completed, results) = mpsc::channel();
    let worker = thread::spawn(move || {
        let result = block_on(NativeProcessSpawn::new().run(command));
        let _ = completed.send(result);
    });
    let startup_deadline = Instant::now() + Duration::from_secs(1);
    let pid = loop {
        if let Some(pid) = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
        {
            break pid.to_string();
        }
        assert!(
            Instant::now() < startup_deadline,
            "the actual captured child must announce its PID"
        );
        thread::sleep(Duration::from_millis(5));
    };
    let owned = OwnedStoppedChild::observe(pid, CancelToken::new());
    std::fs::write(&release_file, b"go").expect("the identified child may stop and resume");
    let output = match results.recv_timeout(Duration::from_secs(3)) {
        Ok(result) => result.expect("the actual unbounded process completes after being resumed"),
        Err(error) => {
            drop(owned);
            let _ = results.recv_timeout(Duration::from_secs(3));
            panic!("the owned helper must resume the captured child within bounds: {error}");
        }
    };
    worker.join().expect("the captured-process worker finishes");
    assert_eq!(output.status, ExitStatus::Code(0));
    assert_eq!(output.stdout, b"resumed-output\n");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(output.completeness, OutputCompleteness::Complete);
    assert_eq!(
        NativeBackgroundProcesses::new(trogonai_harness_host::Tracer::disabled()).match_token(&owned.pid, &owned.token),
        TokenMatch::Missing,
        "the resumed actual child must be reaped"
    );
}
