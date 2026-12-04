use futures_executor::block_on;
use futures_util::StreamExt;

use super::*;

fn sessions() -> NativeForegroundSessions {
    NativeForegroundSessions::new(Tracer::disabled())
}

fn wrapper_command() -> Command {
    Command::new("sh").arg("-lc").arg(SUPERVISOR_WRAPPER)
}

#[test]
fn executable_reports_where_this_binary_lives() {
    let path = sessions().executable().expect("every test binary has a path on disk");
    assert!(
        std::path::Path::new(&path).exists(),
        "the reported executable should exist: {path}"
    );
}

#[test]
fn a_supervisor_that_announces_ready_and_runs_a_script_is_read_back() {
    let launcher = sessions();
    let mut handle =
        block_on(launcher.start(wrapper_command())).expect("a supervisor wrapper can be started with three pipes");

    loop {
        match block_on(handle.ready(Duration::from_secs(5))) {
            ReadySignal::Ready => break,
            ReadySignal::Waiting => {}
            other => panic!("supervisor reported an unexpected ready signal: {other:?}"),
        }
    }

    block_on(handle.release(b"printf 'ran\\n'")).expect("the release write succeeds");

    let mut events = handle.output().expect("output is handed out once");
    let mut out = String::new();
    let mut status = None;
    block_on(async {
        while let Some(event) = events.next().await {
            match event.expect("the supervisor stream stays healthy") {
                PipelineEvent::Wrote {
                    stream: PipelineStream::Stdout,
                    bytes,
                    ..
                } => out.push_str(&String::from_utf8_lossy(&bytes)),
                PipelineEvent::Ended { status: ended, .. } => {
                    status = Some(ended);
                    break;
                }
                _ => {}
            }
        }
    });
    assert_eq!(out, "ran\n");
    assert_eq!(status, Some(ExitStatus::Code(0)));
}

#[test]
fn ending_a_supervisor_before_ready_kills_only_the_process() {
    let launcher = sessions();
    let mut handle =
        block_on(launcher.start(Command::new("sleep").arg("30"))).expect("sleep can be started with three pipes");

    block_on(handle.end(SessionPhase::BeforeReady));
    assert_eq!(
        block_on(handle.ready(Duration::from_millis(1))),
        ReadySignal::Ended,
        "once cleanup has closed the pipes, nothing is left to wait on"
    );
}
