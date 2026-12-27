//! A host whose guest does what the test asks for, for the failures a real one does not show on demand.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use trogon_sandbox_contract::{OutputStream, OutputTruncation};
use trogon_sandbox_wasmkernel_protocol::{
    Capacities, ErrorCode, Exit, Exited, Frame, HostMessage, Opened, OutputLimit, ProtocolVersion, RequestId,
    TimeLimit, WorkerMessage,
};
use trogon_std::env::{ReadEnv as _, SystemEnv};

use crate::constants::{FAKE_HOST_ARGS, FAKE_MAX_RUNNING};
use crate::support::TestResult;

type Out = Arc<Mutex<File>>;

/// Passes at once unless a worker started this binary as its host.
#[test]
fn fake_host() -> TestResult {
    let Ok(args) = SystemEnv.var(FAKE_HOST_ARGS) else {
        return Ok(());
    };
    let mut out = File::options().write(true).open("/dev/fd/3")?;
    let option = |name: &str| args.split_once(name).and_then(|(_, rest)| rest.split(' ').next());
    let behavior = option("--prepare=").unwrap_or_default().to_owned();
    if args.contains("--doctor") {
        let available = behavior != "unavailable";
        let memory = if behavior == "other-size" { 256 } else { 512 };
        writeln!(
            out,
            r#"{{"available":{available},"reason":"no kernel","cpus":2,"memory_mib":{memory},"egress":"none"}}"#
        )?;
        std::process::exit(i32::from(!available));
    }
    let state = PathBuf::from(option("--state-dir ").ok_or("no state folder")?);
    let folder = File::open(&state)?;
    folder.try_lock()?;
    serve(Arc::new(Mutex::new(out)), &behavior, &state)
}

fn send(out: &Out, message: HostMessage, payload: &[u8]) -> TestResult {
    let mut out = out.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(Frame::new(message, payload.to_vec())?.write_to(&mut *out)?)
}

fn serve(out: Out, behavior: &str, state: &Path) -> TestResult {
    let version = ProtocolVersion::CURRENT;
    send(&out, HostMessage::Hello { version }, b"")?;
    if behavior == "fails-to-start" {
        let failed = HostMessage::Error {
            id: None,
            code: ErrorCode::Other,
            message: "kernels: /operator/secret-path".into(),
        };
        return send(&out, failed, b"");
    }
    let mut stdin = io::stdin().lock();
    if behavior != "never-ready" {
        send(&out, ready()?, b"")?;
    }
    let mut running: HashMap<RequestId, Arc<Mutex<bool>>> = HashMap::new();
    while let Some(frame) = Frame::read_from(&mut stdin)? {
        let (message, stdin) = frame.into_parts();
        match message {
            // Only file operations have a stdin. They stay unanswered, so a test can count them.
            WorkerMessage::Run(request) if !stdin.is_empty() => {
                File::create_new(state.join(format!("stdin-{}", request.id)))?;
            }
            WorkerMessage::Run(request) => {
                let killed = Arc::new(Mutex::new(false));
                running.insert(request.id, killed.clone());
                let (out, argv) = (out.clone(), request.command.argv().to_vec());
                thread::spawn(move || run(&out, request.id, &argv, &killed).unwrap_or_else(|_| std::process::exit(1)));
            }
            WorkerMessage::Kill { id } => {
                if let Some(killed) = running.get(&id) {
                    *killed.lock().unwrap_or_else(PoisonError::into_inner) = true;
                }
            }
            _ => {}
        }
    }
    if behavior == "outlives-stdin" {
        thread::sleep(Duration::from_secs(600));
    }
    std::process::exit(0);
}

fn ready() -> TestResult<HostMessage> {
    Ok(HostMessage::Ready {
        opened: Opened::Fresh,
        capacities: Capacities {
            cpus: 2,
            memory_mib: 512,
            max_running_per_sandbox: FAKE_MAX_RUNNING,
            max_time_limit_ms: TimeLimit::new(Duration::from_secs(3600))?,
            max_output_bytes: OutputLimit::new(u64::MAX),
            max_file_bytes: 16 << 20,
        },
    })
}

/// `print TEXT`, `exit STATUS`, `hang`, `mute`, `flood`, `refuse`, `die` and `garble`. Anything else ends with status 0.
fn run(out: &Out, id: RequestId, argv: &[String], killed: &Mutex<bool>) -> TestResult {
    let (program, arg) = (
        argv.first().map(String::as_str),
        argv.get(1).map(String::as_str).unwrap_or_default(),
    );
    if program == Some("refuse") {
        let refused = HostMessage::Error {
            id: Some(id),
            code: ErrorCode::CommandTooLong,
            message: "too long".into(),
        };
        return send(out, refused, b"");
    }
    send(out, HostMessage::Started { id, pid: 100 }, b"")?;
    let mut exit = Exit::Status(0);
    match program {
        Some("print") => {
            let stream = OutputStream::Stdout;
            send(out, HostMessage::Output { id, stream }, arg.as_bytes())?;
        }
        Some("exit") => exit = Exit::Status(arg.parse()?),
        Some("die") => std::process::exit(1),
        Some("garble") => {
            let mut out = out.lock().unwrap_or_else(PoisonError::into_inner);
            out.write_all(&[0xff; 64])?;
        }
        // From here on the host never says how the command ended.
        Some("mute") => return Ok(()),
        Some("flood") => {
            let stream = OutputStream::Stdout;
            loop {
                send(out, HostMessage::Output { id, stream }, &[b'x'; 64 << 10])?;
            }
        }
        Some("hang") => {
            while !*killed.lock().unwrap_or_else(PoisonError::into_inner) {
                thread::sleep(Duration::from_millis(10));
            }
            exit = Exit::Interrupted;
        }
        _ => {}
    }
    let exited = Exited {
        id,
        exit,
        stdout_truncated: OutputTruncation::Complete,
        stderr_truncated: OutputTruncation::Complete,
    };
    send(out, HostMessage::Exited(exited), b"")
}
