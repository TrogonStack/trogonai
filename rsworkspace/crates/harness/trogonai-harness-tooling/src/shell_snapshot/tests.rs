use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex as StdMutex};

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, ScriptedPipeline};
use trogonai_harness_host::trace::CapturingTraceSink;

use super::*;

#[derive(Default)]
struct Counting(AtomicUsize);

impl Entropy for Counting {
    fn fill(&self, bytes: &mut [u8]) {
        let next = self.0.fetch_add(1, Ordering::SeqCst);
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::try_from((next + index) % 256).unwrap_or(0);
        }
    }
}

#[derive(Default)]
struct Stamps(StdMutex<HashMap<PathBuf, FileStamp>>);

impl Stamps {
    fn touch(&self, path: &str, size: u64) {
        self.0.lock().expect("stamps").insert(
            PathBuf::from(path),
            FileStamp {
                inode: 1,
                size,
                modified_ns: i128::from(size),
                changed_ns: 0,
            },
        );
    }
}

impl StartupFileStamps for Stamps {
    fn stamp(&self, path: &Path) -> Option<FileStamp> {
        self.0.lock().expect("stamps").get(path).copied()
    }
}

struct Gate {
    open: StdMutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn closed() -> Arc<Self> {
        Arc::new(Self {
            open: StdMutex::new(false),
            changed: Condvar::new(),
        })
    }

    fn open(&self) {
        *self.open.lock().expect("gate") = true;
        self.changed.notify_all();
    }

    fn pass(&self) {
        let mut open = self.open.lock().expect("gate");
        while !*open {
            open = self.changed.wait(open).expect("gate");
        }
    }
}

struct Scripted {
    runs: AtomicUsize,
    gate: Option<Arc<Gate>>,
    outcome: Box<dyn Fn(usize) -> Result<CapturedShellState, CaptureFailure> + Send + Sync>,
    during: Box<dyn Fn() + Send + Sync>,
}

impl StartupCapture for Scripted {
    fn capture(&self, _: &CaptureRequest<'_>) -> Result<CapturedShellState, CaptureFailure> {
        let run = self.runs.fetch_add(1, Ordering::SeqCst);
        (self.during)();
        if let Some(gate) = &self.gate {
            gate.pass();
        }
        (self.outcome)(run)
    }
}

fn state(names: &[&str], zdotdir: Option<&str>) -> CapturedShellState {
    let nonce = SnapshotNonce::from_bytes([7; NONCE_BYTES]);
    let hex = nonce.as_hex().to_owned();
    let mut payload = format!("TROGONAISNAP:{hex}:ENV\0A=1\0").into_bytes();
    if let Some(zdotdir) = zdotdir {
        payload.extend_from_slice(format!("ZDOTDIR={zdotdir}\0").as_bytes());
    }
    payload.extend_from_slice(format!("TROGONAISNAP:{hex}:NAMES\0").as_bytes());
    for name in names {
        payload.extend_from_slice(format!("{name}\0").as_bytes());
    }
    payload.extend_from_slice(format!("TROGONAISNAP:{hex}:REPLAY\0\0TROGONAISNAP:{hex}:END\0").as_bytes());
    CapturedShellState::decode(&payload, &nonce).expect("decodes")
}

fn scripted(
    gate: Option<Arc<Gate>>,
    outcome: impl Fn(usize) -> Result<CapturedShellState, CaptureFailure> + Send + Sync + 'static,
) -> Arc<Scripted> {
    Arc::new(Scripted {
        runs: AtomicUsize::new(0),
        gate,
        outcome: Box::new(outcome),
        during: Box::new(|| {}),
    })
}

fn owner(capture: Arc<Scripted>, stamps: Arc<Stamps>) -> ShellSnapshots {
    ShellSnapshots::new(
        capture,
        stamps,
        Arc::new(Counting::default()),
        StartupDirectories::new(Some(PathBuf::from("/home/u")), None),
    )
}

const ZSH: &str = "/bin/zsh";

fn acquire(owner: &ShellSnapshots, cancel: &CancelToken) -> Result<Acquired, AcquireError> {
    let clock = FixedClock::new();
    block_on(owner.acquire(
        Path::new(ZSH),
        "/w",
        WaitControl {
            cancel,
            deadline: RunDeadline::none(),
            clock: &clock,
        },
    ))
}

fn leased(acquired: Result<Acquired, AcquireError>) -> Lease {
    match acquired {
        Ok(Acquired::Snapshot(lease)) => lease,
        other => panic!("expected a lease, got {other:?}"),
    }
}

#[test]
fn concurrent_commands_share_one_capture() {
    let gate = Gate::closed();
    let capture = scripted(Some(Arc::clone(&gate)), |_| Ok(state(&["ll"], None)));
    let owner = owner(Arc::clone(&capture), Arc::new(Stamps::default()));
    let waiters: Vec<_> = (0..4)
        .map(|_| {
            let owner = owner.clone();
            thread::spawn(move || leased(acquire(&owner, &CancelToken::new())).generation().id())
        })
        .collect();
    thread::sleep(Duration::from_millis(50));
    gate.open();
    let ids: Vec<_> = waiters.into_iter().map(|w| w.join().expect("waiter")).collect();
    assert!(ids.iter().all(|id| *id == ids[0]));
    assert_eq!(capture.runs.load(Ordering::SeqCst), 1);
}

#[test]
fn a_cancelled_waiter_stops_waiting_and_the_capture_still_finishes() {
    let gate = Gate::closed();
    let capture = scripted(Some(Arc::clone(&gate)), |_| Ok(state(&[], None)));
    let owner = owner(Arc::clone(&capture), Arc::new(Stamps::default()));
    let cancel = CancelToken::new();
    let waiter = {
        let owner = owner.clone();
        let cancel = cancel.clone();
        thread::spawn(move || acquire(&owner, &cancel))
    };
    thread::sleep(Duration::from_millis(30));
    cancel.cancel();
    assert_eq!(waiter.join().expect("waiter").map(|_| ()), Err(AcquireError::Cancelled));
    gate.open();
    leased(acquire(&owner, &CancelToken::new()));
    assert_eq!(capture.runs.load(Ordering::SeqCst), 1);
}

#[test]
fn a_waiter_past_its_deadline_stops_waiting() {
    let gate = Gate::closed();
    let capture = scripted(Some(Arc::clone(&gate)), |_| Ok(state(&[], None)));
    let owner = owner(capture, Arc::new(Stamps::default()));
    let clock = FixedClock::new();
    let deadline = RunDeadline::new(now_ms(&clock), 1);
    clock.advance(Duration::from_millis(5));
    let outcome = block_on(owner.acquire(
        Path::new(ZSH),
        "/w",
        WaitControl {
            cancel: &CancelToken::new(),
            deadline,
            clock: &clock,
        },
    ));
    assert_eq!(outcome.map(|_| ()), Err(AcquireError::TimedOut));
    gate.open();
}

#[test]
fn a_failed_capture_falls_back_with_one_notice_and_recovers_when_files_change() {
    let stamps = Arc::new(Stamps::default());
    let capture = scripted(None, |run| {
        if run == 0 {
            Err(CaptureFailure::TimedOut)
        } else {
            Ok(state(&[], None))
        }
    });
    let owner = owner(Arc::clone(&capture), Arc::clone(&stamps));
    assert!(matches!(
        acquire(&owner, &CancelToken::new()),
        Ok(Acquired::FullStartup)
    ));
    assert!(matches!(
        acquire(&owner, &CancelToken::new()),
        Ok(Acquired::FullStartup)
    ));
    assert!(owner.startup_names_unknown());
    assert!(owner.requires_review("ls"));
    let notice = owner.take_result_notice().expect("one result notice");
    assert!(notice.as_str().contains("did not finish within 10 s"));
    assert!(notice.as_str().len() <= MAX_NOTICE_BYTES);
    assert!(owner.take_result_notice().is_none());
    assert!(owner.take_person_notice().is_some());
    assert!(owner.take_person_notice().is_none());
    assert_eq!(capture.runs.load(Ordering::SeqCst), 1);

    stamps.touch("/home/u/.zshrc", 3);
    leased(acquire(&owner, &CancelToken::new()));
    assert_eq!(capture.runs.load(Ordering::SeqCst), 2);
    assert!(!owner.startup_names_unknown());
}

#[test]
fn a_startup_file_edit_moves_the_epoch_and_recaptures() {
    let stamps = Arc::new(Stamps::default());
    stamps.touch("/home/u/.zshrc", 1);
    let capture = scripted(None, |_| Ok(state(&[], None)));
    let owner = owner(Arc::clone(&capture), Arc::clone(&stamps));
    let first = leased(acquire(&owner, &CancelToken::new()));
    assert_eq!(first.generation().epoch(), ApprovalEpoch::FIRST);
    stamps.touch("/home/u/.zshrc", 2);
    owner.check_startup_files();
    assert_eq!(owner.approval_epoch(), ApprovalEpoch::FIRST.next());
    let second = leased(acquire(&owner, &CancelToken::new()));
    assert_ne!(first.generation().id(), second.generation().id());
    assert_eq!(second.generation().epoch(), ApprovalEpoch::FIRST.next());
    assert_eq!(first.generation().epoch(), ApprovalEpoch::FIRST);
}

#[test]
fn an_edit_made_while_the_capture_runs_still_counts() {
    let stamps = Arc::new(Stamps::default());
    stamps.touch("/home/u/.zshrc", 1);
    let during_stamps = Arc::clone(&stamps);
    let capture = Arc::new(Scripted {
        runs: AtomicUsize::new(0),
        gate: None,
        outcome: Box::new(|_| Ok(state(&[], None))),
        during: Box::new(move || during_stamps.touch("/home/u/.zshrc", 9)),
    });
    let owner = owner(Arc::clone(&capture), stamps);
    leased(acquire(&owner, &CancelToken::new()));
    leased(acquire(&owner, &CancelToken::new()));
    assert_eq!(capture.runs.load(Ordering::SeqCst), 2);
}

#[test]
fn a_moved_zdotdir_is_watched_too() {
    let stamps = Arc::new(Stamps::default());
    let capture = scripted(None, |_| Ok(state(&[], Some("/home/u/.config/zsh"))));
    let owner = owner(Arc::clone(&capture), Arc::clone(&stamps));
    leased(acquire(&owner, &CancelToken::new()));
    leased(acquire(&owner, &CancelToken::new()));
    assert_eq!(capture.runs.load(Ordering::SeqCst), 1);
    stamps.touch("/home/u/.config/zsh/.zshrc", 4);
    leased(acquire(&owner, &CancelToken::new()));
    assert_eq!(capture.runs.load(Ordering::SeqCst), 2);
}

#[test]
fn a_reload_is_one_epoch_however_often_it_is_asked() {
    let capture = scripted(None, |_| Ok(state(&[], None)));
    let owner = owner(capture, Arc::new(Stamps::default()));
    owner.mark_dirty(DirtyReason::UserReload);
    owner.mark_dirty(DirtyReason::AgentReload);
    assert_eq!(owner.approval_epoch(), ApprovalEpoch::FIRST.next());
}

#[test]
fn a_remembered_grant_lapses_when_the_epoch_moves() {
    let capture = scripted(None, |_| Ok(state(&[], None)));
    let owner = owner(capture, Arc::new(Stamps::default()));
    assert!(owner.shell_grant_current("make test"));
    owner.record_shell_grant("make test");
    assert!(owner.shell_grant_current("make test"));
    owner.mark_dirty(DirtyReason::UserReload);
    assert!(!owner.shell_grant_current("make test"));
    assert!(!owner.shell_grant_current("cargo test"));
    owner.record_shell_grant("make test");
    assert!(owner.shell_grant_current("make test"));
}

#[test]
fn startup_names_send_a_command_to_review() {
    let capture = scripted(None, |_| Ok(state(&["ls", "gco"], None)));
    let owner = owner(capture, Arc::new(Stamps::default()));
    assert!(!owner.requires_review("ls -la"));
    leased(acquire(&owner, &CancelToken::new()));
    assert!(owner.requires_review("ls -la"));
    assert!(owner.requires_review("git status && gco main"));
    assert!(!owner.requires_review("git status"));
}

#[test]
fn a_failed_replay_only_fails_the_generation_it_was_for() {
    let stamps = Arc::new(Stamps::default());
    let capture = scripted(None, |_| Ok(state(&[], None)));
    let owner = owner(capture, Arc::clone(&stamps));
    let old = leased(acquire(&owner, &CancelToken::new()));
    owner.mark_dirty(DirtyReason::UserReload);
    let current = leased(acquire(&owner, &CancelToken::new()));
    owner.mark_replay_failed(&old);
    assert!(!owner.startup_names_unknown());
    owner.mark_replay_failed(&current);
    assert!(owner.startup_names_unknown());
    assert!(
        owner
            .take_result_notice()
            .expect("notice")
            .as_str()
            .contains("could not be restored")
    );
    assert!(matches!(
        acquire(&owner, &CancelToken::new()),
        Ok(Acquired::FullStartup)
    ));
}

#[test]
fn approvals_bind_to_the_epoch_only_where_an_owner_captures() {
    assert_eq!(startup_approval(None), StartupApproval::Unbound);
    let capture = scripted(None, |_| Ok(state(&[], None)));
    let owner = owner(capture, Arc::new(Stamps::default()));
    assert_eq!(
        startup_approval(Some(&owner)),
        StartupApproval::Epoch(ApprovalEpoch::FIRST)
    );
}

#[test]
fn a_notice_never_outgrows_its_bound() {
    for failure in [
        CaptureFailure::UnsupportedShell,
        CaptureFailure::SpawnFailed,
        CaptureFailure::TimedOut,
        CaptureFailure::TooLarge,
        CaptureFailure::Incomplete,
        CaptureFailure::ReplayFailed,
    ] {
        assert!(StartupNotice::after(failure).as_str().len() <= MAX_NOTICE_BYTES);
    }
}

struct Repeating(u8);

impl Entropy for Repeating {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(self.0);
    }
}

const SECRET_VALUE: &str = "s3cr3t-token-from-a-startup-file";
const STDERR_TEXT: &str = "zsh: welcome banner nobody should log";

fn traced_nonce() -> SnapshotNonce {
    SnapshotNonce::from_bytes([7; NONCE_BYTES])
}

fn snapshot_payload() -> Vec<u8> {
    let hex = traced_nonce().as_hex().to_owned();
    format!(
        "TROGONAISNAP:{hex}:ENV\0TROGONAI_TOKEN={SECRET_VALUE}\0TROGONAISNAP:{hex}:NAMES\0gco_private\0\
             TROGONAISNAP:{hex}:REPLAY\0alias gco_private='git checkout'\0TROGONAISNAP:{hex}:END\0"
    )
    .into_bytes()
}

fn wrote(stream: PipelineStream, bytes: &[u8]) -> PipelineEvent {
    PipelineEvent::Wrote {
        stage: 0,
        stream,
        bytes: bytes.to_vec(),
    }
}

fn ended(status: ExitStatus) -> PipelineEvent {
    PipelineEvent::Ended {
        status,
        completeness: trogonai_harness_host::OutputCompleteness::Complete,
    }
}

fn traced_capture(
    script: ScriptedPipeline,
    max_bytes: usize,
) -> (Result<CapturedShellState, CaptureFailure>, Vec<String>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::new(Arc::new(FixedClock::new())).with_sink(sink.clone());
    let capture = ShellCapture::new(
        Arc::new(script),
        Arc::new(Repeating(7)),
        Arc::new(FixedClock::new()),
        TargetOs::Linux,
    )
    .limited_to(CAPTURE_TIMEOUT, max_bytes)
    .traced_by(Arc::new(tracer));
    let outcome = capture.capture(&CaptureRequest {
        shell: Path::new(ZSH),
        cwd: "/w",
    });
    (outcome, sink.lines())
}

fn assert_in_order(lines: &[String], expected: &[&str]) {
    let mut from = 0;
    for wanted in expected {
        let found = lines[from..]
            .iter()
            .position(|line| line.contains(wanted))
            .unwrap_or_else(|| panic!("no line containing {wanted:?} after line {from} in {lines:#?}"));
        from += found + 1;
    }
}

fn assert_reveals_no_payload(lines: &[String]) {
    let written = lines.concat();
    for secret in [SECRET_VALUE, STDERR_TEXT, "gco_private", "git checkout", "TROGONAISNAP"] {
        assert!(!written.contains(secret), "{secret:?} leaked into {written}");
    }
}

#[test]
fn a_traced_capture_reports_each_step_in_counts_and_never_the_payload() {
    let payload = snapshot_payload();
    let (head, tail) = payload.split_at(10);
    let script = ScriptedPipeline::answering(vec![
        wrote(PipelineStream::Stderr, STDERR_TEXT.as_bytes()),
        wrote(PipelineStream::Stdout, head),
        wrote(PipelineStream::Stdout, tail),
        ended(ExitStatus::Signal(9)),
    ]);
    let (outcome, lines) = traced_capture(script, MAX_CAPTURE_BYTES);
    let state = outcome.expect("the capture decodes");
    assert_in_order(
        &lines,
        &[
            "[core] shell snapshot capture started shell=zsh",
            "shell snapshot capture spawned elapsed_ms=",
            &format!(
                "shell snapshot capture first stderr bytes={} elapsed_ms=",
                STDERR_TEXT.len()
            ),
            "shell snapshot capture first stdout bytes=10 elapsed_ms=",
            &format!(
                "shell snapshot capture read ended reason=complete payload_bytes={} stderr_bytes={} elapsed_ms=",
                payload.len(),
                STDERR_TEXT.len()
            ),
            "shell snapshot capture stopping process group",
            "shell snapshot capture shell signaled signal=9",
            &format!(
                "shell snapshot capture payload parsed env_entries=1 names=1 replay_bytes={}",
                state.replay().len()
            ),
        ],
    );
    assert_reveals_no_payload(&lines);
    assert!(!state.reveals_any_value(&lines.concat()));
}

#[test]
fn stderr_still_queued_when_the_end_marker_arrives_is_traced() {
    let script = ScriptedPipeline::answering(vec![
        wrote(PipelineStream::Stdout, &snapshot_payload()),
        wrote(PipelineStream::Stderr, STDERR_TEXT.as_bytes()),
        ended(ExitStatus::Signal(9)),
    ]);
    let (outcome, lines) = traced_capture(script, MAX_CAPTURE_BYTES);
    outcome.expect("the capture decodes");
    assert_in_order(
        &lines,
        &[
            "shell snapshot capture read ended reason=complete",
            "shell snapshot capture stopping process group",
            &format!(
                "shell snapshot capture first stderr bytes={} elapsed_ms=",
                STDERR_TEXT.len()
            ),
            &format!(
                "shell snapshot capture settled stderr_bytes={} elapsed_ms=",
                STDERR_TEXT.len()
            ),
            "shell snapshot capture shell signaled signal=9",
        ],
    );
    assert_reveals_no_payload(&lines);
}

#[test]
fn a_shell_that_closes_stdout_before_the_end_marker_is_traced_without_a_stop() {
    let payload = snapshot_payload();
    let partial = &payload[..payload.len() / 2];
    let script = ScriptedPipeline::answering(vec![wrote(PipelineStream::Stdout, partial), ended(ExitStatus::Code(1))]);
    let (outcome, lines) = traced_capture(script, MAX_CAPTURE_BYTES);
    assert_eq!(outcome.map(|_| ()), Err(CaptureFailure::Incomplete));
    assert_in_order(
        &lines,
        &[
            &format!(
                "read ended reason=stdout_closed_before_end_marker payload_bytes={} stderr_bytes=0",
                partial.len()
            ),
            "shell snapshot capture shell exited code=1",
        ],
    );
    assert!(!lines.iter().any(|line| line.contains("stopping process group")));
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("payload parsed") || line.contains("payload rejected"))
    );
    assert_reveals_no_payload(&lines);
}

#[test]
fn a_payload_without_its_sections_is_traced_as_rejected_after_the_stop() {
    let hex = traced_nonce().as_hex().to_owned();
    let script = ScriptedPipeline::answering(vec![
        wrote(
            PipelineStream::Stdout,
            format!("{SECRET_VALUE}\0TROGONAISNAP:{hex}:END\0").as_bytes(),
        ),
        ended(ExitStatus::Code(0)),
    ]);
    let (outcome, lines) = traced_capture(script, MAX_CAPTURE_BYTES);
    assert_eq!(outcome.map(|_| ()), Err(CaptureFailure::Incomplete));
    assert_in_order(
        &lines,
        &[
            "read ended reason=complete",
            "shell snapshot capture stopping process group",
            "shell snapshot capture shell exited code=0",
            "shell snapshot capture payload rejected err=missing_section",
        ],
    );
    assert_reveals_no_payload(&lines);
}

#[test]
fn a_capture_cut_off_by_its_deadline_or_its_size_says_which() {
    let (outcome, lines) = traced_capture(
        ScriptedPipeline::answering(vec![wrote(PipelineStream::Stdout, b"partial")])
            .then_failing(ProcessError::Timeout(CAPTURE_TIMEOUT)),
        MAX_CAPTURE_BYTES,
    );
    assert_eq!(outcome.map(|_| ()), Err(CaptureFailure::TimedOut));
    assert_in_order(
        &lines,
        &[
            "read ended reason=timed_out payload_bytes=7 stderr_bytes=0",
            "shell snapshot capture shell ended err=timed_out",
        ],
    );
    assert!(!lines.iter().any(|line| line.contains("stopping process group")));

    let (outcome, lines) = traced_capture(
        ScriptedPipeline::answering(vec![wrote(PipelineStream::Stdout, b"0123456789")])
            .then_failing(ProcessError::Cancelled),
        4,
    );
    assert_eq!(outcome.map(|_| ()), Err(CaptureFailure::TooLarge));
    assert_in_order(
        &lines,
        &[
            "read ended reason=too_large payload_bytes=10 stderr_bytes=0",
            "shell snapshot capture stopping process group",
            "shell snapshot capture shell ended err=stopped",
        ],
    );
}

#[test]
fn an_unsupported_shell_is_traced_without_starting_anything() {
    let sink = Arc::new(CapturingTraceSink::new());
    let script = ScriptedPipeline::default();
    let capture = ShellCapture::new(
        Arc::new(script.clone()),
        Arc::new(Repeating(7)),
        Arc::new(FixedClock::new()),
        TargetOs::Linux,
    )
    .traced_by(Arc::new(
        Tracer::new(Arc::new(FixedClock::new())).with_sink(sink.clone()),
    ));
    let outcome = capture.capture(&CaptureRequest {
        shell: Path::new("/bin/fish"),
        cwd: "/w",
    });
    assert_eq!(outcome.map(|_| ()), Err(CaptureFailure::UnsupportedShell));
    assert!(script.started().is_empty());
    assert_eq!(sink.lines().len(), 1);
    assert!(
        sink.written()
            .contains("shell snapshot capture refused shell=unsupported")
    );
}
