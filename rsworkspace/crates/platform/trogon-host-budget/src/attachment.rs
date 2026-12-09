//! Deliver the caller's environment and original open stdio handles to the held command.
//! The supervisor keeps its own control channel, independent of terminal I/O.
use std::io::{IoSlice, IoSliceMut, Write};
use std::mem::MaybeUninit;
use std::os::fd::AsFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, ensure};
use rustix::net::{self, RecvAncillaryBuffer, RecvAncillaryMessage, SendAncillaryBuffer, SendAncillaryMessage};
use serde::{Deserialize, Serialize};
use trogon_std::env::{EnumerateEnv as _, SystemEnv};

#[derive(Deserialize, Serialize)]
pub struct CommandSpec {
    argv: Vec<String>,
    env: Vec<(Vec<u8>, Vec<u8>)>,
    cwd: PathBuf,
    mask: libc::mode_t,
    lease: u64,
    cpu: u32,
    jobserver: Option<String>,
}

impl CommandSpec {
    pub fn new(
        argv: &[String],
        lease: u64,
        cpu: u32,
        jobserver: Option<String>,
        mask: libc::mode_t,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            argv: argv.to_vec(),
            cwd: std::env::current_dir()?,
            mask,
            env: SystemEnv
                .vars_os()
                .into_iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec()))
                .collect(),
            lease,
            cpu,
            jobserver,
        })
    }
}

pub fn send(stream: UnixStream, spec: CommandSpec) -> anyhow::Result<()> {
    let (stdin, stdout, stderr) = (std::io::stdin(), std::io::stdout(), std::io::stderr());
    let fds = [stdin.as_fd(), stdout.as_fd(), stderr.as_fd()];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    ensure!(
        control.push(SendAncillaryMessage::ScmRights(&fds)),
        "stdio control frame too small"
    );
    net::sendmsg(&stream, &[IoSlice::new(b"I")], &mut control, net::SendFlags::empty())?;
    let mut writer = std::io::BufWriter::new(&stream);
    serde_json::to_writer(&mut writer, &spec)?;
    writer.flush()?;
    Ok(())
}

/// Runs the command `endpoint` hands over. With no `exit_file` the helper becomes the
/// command. With one it stays the command's parent, waits for it and writes how it
/// ended to `exit_file`: a daemon that restarts while the command runs cannot collect
/// the code itself, so the next one reads it there ([`crate::lifecycle::adopt`]).
pub fn exec(endpoint: &Path, exit_file: Option<&Path>) -> anyhow::Result<()> {
    let stream = UnixStream::connect(endpoint)?;
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let mut byte = [0];
    let frame = net::recvmsg(
        &stream,
        &mut [IoSliceMut::new(&mut byte)],
        &mut control,
        net::RecvFlags::empty(),
    )?;
    ensure!(frame.bytes == 1 && byte == *b"I", "missing stdio");
    let Some(RecvAncillaryMessage::ScmRights(fds)) = control.drain().next() else {
        anyhow::bail!("missing stdio descriptors")
    };
    let [stdin, stdout, stderr] = fds
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| anyhow::anyhow!("expected three stdio descriptors"))?;
    // Received descriptors do not inherit FD_CLOEXEC from the sender. Only the
    // three standard descriptors should survive Command::exec.
    for fd in [&stdin, &stdout, &stderr] {
        rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC)?;
    }
    let spec: CommandSpec = serde_json::from_reader(std::io::BufReader::new(stream))?;
    let (program, args) = spec.argv.split_first().context("empty command")?;
    let os = std::ffi::OsString::from_vec;
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(spec.cwd)
        .env_clear()
        .envs(spec.env.into_iter().map(|(k, v)| (os(k), os(v))))
        .env("HOSTBUDGET_LEASE", spec.lease.to_string())
        .env("HOSTBUDGET_CPU", spec.cpu.to_string())
        .env("NEXTEST_TEST_THREADS", spec.cpu.to_string());
    match &spec.jobserver {
        // Cargo prefers an inherited jobserver over -j, and hands it to rustc and build
        // scripts. Plain MAKEFLAGS stays as the caller set it: make < 4.4 rejects `fifo:`.
        // Ninja (1.13+) reads the jobserver only from MAKEFLAGS, so a direct Ninja run gets it there.
        Some(flags) => {
            if std::path::Path::new(program).file_name().is_some_and(|n| n == "ninja") {
                command.env("MAKEFLAGS", flags);
            }
            command.env("CARGO_MAKEFLAGS", flags).env_remove("CARGO_BUILD_JOBS")
        }
        // The lease's job count, not a jobserver the caller inherited.
        None => command
            .env("CARGO_BUILD_JOBS", spec.cpu.to_string())
            .env("MAKEFLAGS", format!("-j{}", spec.cpu))
            .env_remove("CARGO_MAKEFLAGS"),
    };
    command
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    // This single-threaded helper is about to replace itself with the workload.
    unsafe { libc::umask(spec.mask) };
    let Some(exit_file) = exit_file else {
        return Err(command.exec()).with_context(|| format!("exec {program}"));
    };
    // The daemon signals the whole process group: the command acts on it and the
    // helper waits on. A handler, unlike ignoring the signal, does not pass to the command.
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: the handler does nothing, so it is async-signal-safe.
        unsafe { libc::signal(signal, ignore_signal as *const () as libc::sighandler_t) };
    }
    let status = command.spawn().with_context(|| format!("start {program}"))?.wait()?;
    let code = crate::lifecycle::exit_code(status);
    std::fs::write(exit_file, code.to_string()).with_context(|| format!("write {}", exit_file.display()))?;
    std::process::exit(code)
}

extern "C" fn ignore_signal(_: libc::c_int) {}
