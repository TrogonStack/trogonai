//! Drives the host binary as the worker would.

use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command as HostCommand, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};
use tempfile::TempDir;
use trogon_sandbox_contract::{Digest, EnvVarName, OutputStream};
use trogon_sandbox_wasmkernel_protocol::{
    Command, Env, ErrorCode, Exited, Frame, GuestPath, HostMessage, ProtocolVersion, RunRequest, TimeLimit, Who,
    WorkerMessage,
};

use trogon_std::env::{ReadEnv as _, SystemEnv};

use crate::constants::{KERNELS_ENV_VAR, RUN};

pub type TestResult<T = ()> = Result<T, Box<dyn Error>>;

pub fn kernels() -> TestResult<PathBuf> {
    SystemEnv
        .var_os(KERNELS_ENV_VAR)
        .map(PathBuf::from)
        .ok_or_else(|| format!("set {KERNELS_ENV_VAR} to a kernel set folder").into())
}

/// The folders one or more hosts run with.
pub struct Folders {
    pub kernels: PathBuf,
    pub root: TempDir,
}

impl Folders {
    pub fn new() -> TestResult<Self> {
        Ok(Self {
            kernels: kernels()?,
            root: tempfile::tempdir()?,
        })
    }

    pub fn args(&self) -> TestResult<Vec<OsString>> {
        let sums = fs::read(self.kernels.join("SHA256SUMS"))?;
        Ok(vec![
            "--kernels".into(),
            self.kernels.clone().into(),
            "--kernels-sha256".into(),
            Digest::from_sha256(Sha256::digest(sums).into()).as_str().into(),
            "--cache-dir".into(),
            self.root.path().join("cache").into(),
        ])
    }

    /// Starts a host with a state folder of its own.
    pub fn spawn(&self, state: &str, more: &[&str]) -> TestResult<Host> {
        let mut command = host();
        command
            .args(self.args()?)
            .arg("--state-dir")
            .arg(self.root.path().join(state))
            .args(more);
        Host::spawn(command)
    }

    pub fn start(&self, state: &str, more: &[&str]) -> TestResult<Host> {
        self.spawn(state, more)?.ready()
    }
}

pub fn host() -> HostCommand {
    HostCommand::new(env!("CARGO_BIN_EXE_trogon-sandbox-wasmkernel-host"))
}

pub struct Host {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: ChildStdout,
}

/// What one run answered.
#[derive(Debug)]
pub struct Ran {
    pub exited: Exited,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Host {
    pub fn spawn(mut command: HostCommand) -> TestResult<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut host = Self {
            stdin: child.stdin.take(),
            stdout: child.stdout.take().ok_or("no stdout")?,
            child,
        };
        let version = ProtocolVersion::CURRENT;
        host.send(WorkerMessage::Hello { version })?;
        assert_eq!(host.next()?.0, HostMessage::Hello { version });
        Ok(host)
    }

    pub fn ready(mut self) -> TestResult<Self> {
        match self.next()?.0 {
            HostMessage::Ready { .. } => Ok(self),
            other => Err(format!("not ready: {other:?}").into()),
        }
    }

    pub fn send(&mut self, message: WorkerMessage) -> TestResult {
        self.send_with(message, Vec::new())
    }

    pub fn send_with(&mut self, message: WorkerMessage, payload: Vec<u8>) -> TestResult {
        let stdin = self.stdin.as_mut().ok_or("stdin is closed")?;
        Ok(Frame::new(message, payload)?.write_to(stdin)?)
    }

    pub fn next(&mut self) -> TestResult<(HostMessage, Vec<u8>)> {
        let frame = Frame::read_from(&mut self.stdout)?.ok_or("the host closed its stdout")?;
        Ok(frame.into_parts())
    }

    /// Runs a request alone and collects its output.
    pub fn run(&mut self, request: RunRequest, stdin: &[u8]) -> TestResult<Ran> {
        let id = request.id;
        self.send_with(WorkerMessage::Run(request), stdin.to_vec())?;
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        loop {
            match self.next()? {
                (HostMessage::Started { id: of, .. }, _) if of == id => {}
                (HostMessage::Output { id: of, stream }, bytes) if of == id => match stream {
                    OutputStream::Stdout => stdout.extend(bytes),
                    OutputStream::Stderr => stderr.extend(bytes),
                },
                (HostMessage::Exited(exited), _) if exited.id == id => {
                    return Ok(Ran { exited, stdout, stderr });
                }
                (other, _) => return Err(format!("not an answer to the run: {other:?}").into()),
            }
        }
    }

    /// Starts a request and returns once its process runs in the guest.
    pub fn begin(&mut self, request: RunRequest) -> TestResult<u32> {
        let id = request.id;
        self.send(WorkerMessage::Run(request))?;
        match self.next()?.0 {
            HostMessage::Started { id: of, pid } if of == id => Ok(pid),
            other => Err(format!("not started: {other:?}").into()),
        }
    }

    /// The stdout of a shell script run as root.
    pub fn sh(&mut self, script: &str) -> TestResult<String> {
        let ran = self.run(root_sh(script)?, b"")?;
        Ok(String::from_utf8(ran.stdout)?)
    }

    /// The code of the error that answers `message`.
    pub fn refused(&mut self, message: WorkerMessage, payload: Vec<u8>) -> TestResult<ErrorCode> {
        self.send_with(message, payload)?;
        match self.next()?.0 {
            HostMessage::Error { id: Some(_), code, .. } => Ok(code),
            other => Err(format!("not refused: {other:?}").into()),
        }
    }

    pub fn save(&mut self) -> TestResult<(PathBuf, Digest)> {
        self.send(WorkerMessage::Save { id: RUN })?;
        match self.next()?.0 {
            HostMessage::Saved { file, sha256, .. } => Ok((file, sha256)),
            other => Err(format!("not saved: {other:?}").into()),
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Closes stdin, waits up to `within` for the end, and returns what the host logged.
    pub fn retire(mut self, within: Duration) -> TestResult<(ExitStatus, String)> {
        drop(self.stdin.take());
        let end = Instant::now() + within;
        let status = loop {
            if let Some(status) = self.child.try_wait()? {
                break status;
            }
            if Instant::now() > end {
                return Err("the host outlives its stdin".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut logs = String::new();
        self.child.stderr.take().ok_or("no stderr")?.read_to_string(&mut logs)?;
        Ok((status, logs))
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn request(command: &[&str]) -> TestResult<RunRequest> {
    Ok(RunRequest {
        id: RUN,
        command: Command::new(command.iter().copied())?,
        cwd: None,
        env: Env::default(),
        who: Who::User,
        time_limit_ms: TimeLimit::new(Duration::from_secs(60))?,
        max_output_bytes: None,
    })
}

pub fn root_sh(script: &str) -> TestResult<RunRequest> {
    Ok(RunRequest {
        who: Who::Root,
        ..request(&["sh", "-c", script])?
    })
}

pub fn env_of(name: &str, value: &str) -> TestResult<Env> {
    Ok(Env::new(BTreeMap::from([(EnvVarName::new(name)?, value.into())]))?)
}

pub fn path(path: &str) -> TestResult<GuestPath> {
    Ok(GuestPath::new(path)?)
}

pub fn text(path: &Path) -> TestResult<&str> {
    path.to_str().ok_or_else(|| "a path that is not UTF-8".into())
}
