use std::future::pending;
use std::sync::atomic::AtomicUsize;

use async_trait::async_trait;
use trogonai_harness_host::memory::{ScriptedTerminalHandle, ScriptedTerminalSessions};
use trogonai_harness_host::terminal_session::TerminalStartupFailure;
use wasmtime::Engine;

use super::*;

fn launch(program: &str) -> pty::Launch {
    pty::Launch {
        command: values::Command {
            program: program.to_owned(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            parent_environment: values::ParentEnvironment::Cleared,
            timeout_millis: None,
            stdin: None,
        },
        size: values::TerminalSize { columns: 80, rows: 24 },
        bootstrap: None,
    }
}

fn service(sessions: ScriptedTerminalSessions, limits: PtyLimits) -> PtyService {
    PtyService::new(Arc::new(sessions), limits)
}

#[test]
fn generated_pty_import_links_without_activating_the_optional_role() {
    let engine = Engine::default();
    let mut linker = Linker::<PtyService>::new(&engine);
    add_to_linker(&mut linker, |service| service).expect("PTY imports link");
}

#[tokio::test]
async fn lifecycle_output_exit_and_eof_cross_without_process_identity() {
    let handle = ScriptedTerminalHandle::new()
        .saying(TerminalEvent::Lifecycle(TerminalLifecycle::Prepared))
        .saying(TerminalEvent::Lifecycle(TerminalLifecycle::ShellReady(
            trogonai_harness_host::process_lineage::ProcessId::new(47).expect("positive pid"),
        )))
        .saying(TerminalEvent::Lifecycle(TerminalLifecycle::CommandStarted(
            trogonai_harness_host::process_lineage::ProcessId::new(48).expect("positive pid"),
        )))
        .saying(TerminalEvent::Output(b"ready".to_vec()))
        .saying(TerminalEvent::Lifecycle(TerminalLifecycle::StartupFailed(
            TerminalStartupFailure::ProfileFailed,
        )))
        .saying(TerminalEvent::Ended(ExitStatus::Code(7)));
    let sessions = ScriptedTerminalSessions::new().answering(handle);
    let mut service = service(sessions, PtyLimits::default());
    let resource = service.open(launch("shell")).await.expect("opened");
    let session = service.session(resource.rep()).expect("live session");

    assert!(matches!(
        session.next_event(64).await,
        Ok(Some(pty::Event::Lifecycle(pty::Lifecycle::Prepared)))
    ));
    assert!(matches!(
        session.next_event(64).await,
        Ok(Some(pty::Event::Lifecycle(pty::Lifecycle::ShellReady)))
    ));
    assert!(matches!(
        session.next_event(64).await,
        Ok(Some(pty::Event::Lifecycle(pty::Lifecycle::CommandStarted)))
    ));
    assert!(matches!(
        session.next_event(64).await,
        Ok(Some(pty::Event::Output(bytes))) if bytes == b"ready"
    ));
    assert!(matches!(
        session.next_event(64).await,
        Ok(Some(pty::Event::Lifecycle(pty::Lifecycle::StartupFailed(reason))))
            if reason == "profile failed"
    ));
    assert!(matches!(
        session.next_event(64).await,
        Ok(Some(pty::Event::Ended(values::ExitStatus::Code(7))))
    ));
    assert!(matches!(session.next_event(64).await, Ok(None)));
}

#[tokio::test]
async fn input_resize_close_and_generated_drop_own_the_session() {
    let handle = ScriptedTerminalHandle::new();
    let observed = handle.clone();
    let sessions = ScriptedTerminalSessions::new().answering(handle);
    let limits = PtyLimits {
        close_grace: Duration::from_millis(19),
        ..PtyLimits::default()
    };
    let mut service = service(sessions, limits);
    let mut request = launch("shell");
    request.command.stdin = Some(b"initial".to_vec());
    let resource = service.open(request).await.expect("opened");
    let session = service.session(resource.rep()).expect("live session");

    session.write(b"later", limits.write_bytes).await.expect("write");
    session.resize(TerminalSize::new(50, 132)).await.expect("resize");
    session.close_input().await.expect("input closes");
    session.close_input().await.expect("closing input is idempotent");
    assert_eq!(
        session.write(b"too late", limits.write_bytes).await,
        Err(values::ExecutionError::Conflict)
    );
    assert_eq!(observed.written(), vec![b"initial".to_vec(), b"later".to_vec()]);
    assert!(observed.input_closed());
    assert_eq!(observed.resized(), vec![TerminalSize::new(50, 132)]);

    <PtyService as pty::HostSession>::drop(&mut service, Resource::new_own(resource.rep()))
        .expect("generated resource drop");
    assert_eq!(observed.closed(), Some(Duration::from_millis(19)));
    assert!(matches!(
        service.session(resource.rep()),
        Err(values::ExecutionError::Conflict)
    ));
}

#[tokio::test]
async fn service_drop_and_timeout_close_owned_children() {
    let dropped = ScriptedTerminalHandle::new();
    let timed = ScriptedTerminalHandle::new();
    let sessions = ScriptedTerminalSessions::new()
        .answering(dropped.clone())
        .answering(timed.clone());
    let limits = PtyLimits {
        close_grace: Duration::from_millis(13),
        ..PtyLimits::default()
    };
    let mut service = service(sessions, limits);
    service.open(launch("first")).await.expect("first opened");
    let mut timed_launch = launch("second");
    timed_launch.command.timeout_millis = Some(5);
    service.open(timed_launch).await.expect("timed opened");

    // A runner that stalls the whole thread, as a loaded CI host does, must not
    // change what the test sees.
    std::thread::sleep(Duration::from_millis(40));
    // The 5 ms timeout is enforced by a supervising task, which a loaded
    // runner can leave unscheduled for far longer than any fixed sleep here.
    // Wait for the close itself, bounded only so a lost close fails the test
    // instead of hanging it.
    tokio::time::timeout(Duration::from_secs(30), async {
        while timed.closed().is_none() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the timed session was closed by its timeout");
    assert_eq!(timed.closed(), Some(Duration::from_millis(13)));
    drop(service);
    assert_eq!(dropped.closed(), Some(Duration::from_millis(13)));
}

#[tokio::test]
async fn invalid_and_oversized_values_are_refused_before_native_open() {
    let sessions = ScriptedTerminalSessions::new();
    let observed = sessions.clone();
    let limits = PtyLimits {
        write_bytes: 3,
        initial_input_bytes: 3,
        bootstrap_bytes: 3,
        event_bytes: 3,
        timeout: Duration::from_millis(20),
        ..PtyLimits::default()
    };
    let mut service = service(sessions, limits);

    let mut request = launch("shell");
    request.size.rows = 0;
    assert!(matches!(
        service.open(request).await,
        Err(values::ExecutionError::Failed)
    ));
    let mut request = launch("bad\0program");
    request.command.stdin = Some(vec![0; 4]);
    assert!(matches!(
        service.open(request).await,
        Err(values::ExecutionError::Failed)
    ));
    let mut request = launch("shell");
    request.command.timeout_millis = Some(21);
    assert!(matches!(
        service.open(request).await,
        Err(values::ExecutionError::Failed)
    ));
    assert!(observed.opened().is_empty());
}

#[tokio::test]
async fn limits_startup_failures_and_oversized_events_are_typed() {
    let oversized = ScriptedTerminalHandle::new().saying(TerminalEvent::Output(vec![0; 4]));
    let sessions = ScriptedTerminalSessions::new()
        .answering(oversized)
        .answering(ScriptedTerminalHandle::new());
    let limits = PtyLimits {
        sessions: 1,
        event_bytes: 3,
        ..PtyLimits::default()
    };
    let mut active_service = service(sessions, limits);
    let resource = active_service.open(launch("first")).await.expect("opened");
    let session = active_service.session(resource.rep()).expect("live session");
    assert!(matches!(
        session.next_event(limits.event_bytes).await,
        Err(values::ExecutionError::Failed)
    ));
    assert!(matches!(
        active_service.open(launch("second")).await,
        Err(values::ExecutionError::Denied)
    ));

    let refused = ScriptedTerminalSessions::new().then_refusing(TerminalSessionError::Refused("spawn".to_owned()));
    let mut refused = service(refused, PtyLimits::default());
    assert!(matches!(
        refused.open(launch("missing")).await,
        Err(values::ExecutionError::Failed)
    ));
}

struct CancelThenOpen {
    calls: AtomicUsize,
    handle: ScriptedTerminalHandle,
}

#[async_trait]
impl TerminalSessions for CancelThenOpen {
    async fn open(&self, _launch: TerminalLaunch) -> Result<Box<dyn TerminalHandle>, TerminalSessionError> {
        if self.calls.fetch_add(1, Ordering::AcqRel) == 0 {
            pending::<()>().await;
        }
        Ok(Box::new(self.handle.clone()))
    }
}

#[tokio::test]
async fn cancelling_open_releases_the_reserved_resource_slot() {
    let handle = ScriptedTerminalHandle::new();
    let backend = Arc::new(CancelThenOpen {
        calls: AtomicUsize::new(0),
        handle,
    });
    let limits = PtyLimits {
        sessions: 1,
        ..PtyLimits::default()
    };
    let mut service = PtyService::new(backend, limits);
    assert!(
        tokio::time::timeout(Duration::from_millis(5), service.open(launch("cancelled")))
            .await
            .is_err()
    );
    service
        .open(launch("replacement"))
        .await
        .expect("cancelled open released its slot");
}

#[tokio::test]
async fn native_adapter_delivers_eof_output_and_a_reaped_exit() {
    let mut service = PtyService::native(PtyLimits {
        close_grace: Duration::from_millis(50),
        ..PtyLimits::default()
    });
    let mut request = launch("/bin/cat");
    request.command.timeout_millis = Some(2_000);
    let resource = service.open(request).await.expect("native PTY opens");
    let session = service.session(resource.rep()).expect("live session");
    session
        .write(b"native-adapter\n", 64)
        .await
        .expect("input reaches native PTY");
    session.close_input().await.expect("native PTY receives EOF");

    let events = tokio::time::timeout(Duration::from_secs(3), async {
        let mut events = Vec::new();
        while let Some(event) = session.next_event(64 * 1024).await.expect("native event") {
            let ended = matches!(event, pty::Event::Ended(_));
            events.push(event);
            if ended {
                break;
            }
        }
        events
    })
    .await
    .expect("native child reaches a reaped exit");

    assert!(events.iter().any(|event| {
        matches!(event, pty::Event::Output(bytes) if bytes.windows(14).any(|window| window == b"native-adapter"))
    }));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, pty::Event::Ended(values::ExitStatus::Code(0))))
    );
    session.close().await;
}
