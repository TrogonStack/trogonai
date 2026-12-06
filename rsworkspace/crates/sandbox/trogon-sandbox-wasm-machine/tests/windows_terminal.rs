#![cfg(windows)]

use std::{
    error::Error,
    fs::{self, File, OpenOptions},
    io::{self, IsTerminal, Read, Write},
    mem::{size_of, size_of_val},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use trogon_std::env::{ReadEnv, SystemEnv};

use serde::{Deserialize, Serialize};
use trogon_sandbox_wasm_machine::pack_raw_disk;
use windows::{
    Win32::{
        Foundation::{ERROR_BROKEN_PIPE, HANDLE, WAIT_OBJECT_0},
        System::{
            Console::{
                CONSOLE_MODE, COORD, ClosePseudoConsole, CreatePseudoConsole, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT,
                ENABLE_PROCESSED_INPUT, GetConsoleMode, HPCON, SetConsoleMode,
            },
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation, QueryInformationJobObject,
                SetInformationJobObject, TerminateJobObject,
            },
            Pipes::{CreatePipe, PeekNamedPipe},
            Threading::{
                CREATE_SUSPENDED, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
                GetExitCodeProcess, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, ResumeThread, STARTUPINFOEXW,
                TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
            },
        },
    },
    core::{HRESULT, PCWSTR, PWSTR},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const OUTPUT_LIMIT: usize = 1 << 20;
const STARTUP: Duration = Duration::from_secs(90);
const DETACH: Duration = Duration::from_secs(5);
const PROMPT: &str = "Press Ctrl-] to leave the guest console.";

fn handle(value: &impl AsRawHandle) -> HANDLE {
    HANDLE(value.as_raw_handle())
}

fn pipe() -> windows::core::Result<(File, File)> {
    let mut read = HANDLE::default();
    let mut write = HANDLE::default();
    unsafe {
        CreatePipe(&mut read, &mut write, None, 0)?;
        Ok((File::from_raw_handle(read.0), File::from_raw_handle(write.0)))
    }
}

struct PseudoConsole(HPCON);
impl Drop for PseudoConsole {
    fn drop(&mut self) {
        unsafe { ClosePseudoConsole(self.0) };
    }
}

struct Attributes {
    _storage: Vec<usize>,
    pointer: LPPROC_THREAD_ATTRIBUTE_LIST,
}
impl Attributes {
    fn new(console: HPCON) -> windows::core::Result<Self> {
        let mut bytes = 0;
        let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut bytes) };
        if bytes == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let pointer = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
        unsafe { InitializeProcThreadAttributeList(Some(pointer), 1, None, &mut bytes)? };
        let result = Self {
            _storage: storage,
            pointer,
        };
        unsafe {
            UpdateProcThreadAttribute(
                pointer,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                Some(console.0 as *const _),
                size_of::<HPCON>(),
                None,
                None,
            )?;
        }
        Ok(result)
    }
}
impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.pointer) };
    }
}

struct OwnedProcess(OwnedHandle);
impl Drop for OwnedProcess {
    fn drop(&mut self) {
        unsafe {
            if WaitForSingleObject(handle(&self.0), 0) != WAIT_OBJECT_0 {
                let _ = TerminateProcess(handle(&self.0), 1);
                let _ = WaitForSingleObject(handle(&self.0), 5000);
            }
        }
    }
}

struct Terminal {
    process: Option<OwnedProcess>,
    job: Option<OwnedHandle>,
    console: Option<PseudoConsole>,
    input: Option<File>,
    reader: Option<JoinHandle<io::Result<()>>>,
    output: Receiver<Vec<u8>>,
    overflow: Arc<AtomicBool>,
    stopping: Arc<AtomicBool>,
    pending: Vec<u8>,
    transcript: Vec<u8>,
}
impl Terminal {
    fn start() -> Result<Self> {
        let job = unsafe { OwnedHandle::from_raw_handle(CreateJobObjectW(None, PCWSTR::null())?.0) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            SetInformationJobObject(
                handle(&job),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of_val(&limits) as u32,
            )?;
        }
        let (input_read, input) = pipe()?;
        let (mut output_read, output_write) = pipe()?;
        let console = PseudoConsole(unsafe {
            CreatePseudoConsole(COORD { X: 160, Y: 40 }, handle(&input_read), handle(&output_write), 0)?
        });
        drop(input_read);
        drop(output_write);
        let (send, output) = mpsc::sync_channel(16);
        let overflow = Arc::new(AtomicBool::new(false));
        let overflowed = overflow.clone();
        let stopping = Arc::new(AtomicBool::new(false));
        let stopped = stopping.clone();
        let reader = thread::spawn(move || {
            let mut buffer = [0; 4096];
            loop {
                if stopped.load(Ordering::Acquire) {
                    return Ok(());
                }
                let mut available = 0;
                if let Err(error) =
                    unsafe { PeekNamedPipe(handle(&output_read), None, 0, None, Some(&mut available), None) }
                {
                    return if error.code() == HRESULT::from_win32(ERROR_BROKEN_PIPE.0) {
                        Ok(())
                    } else {
                        Err(io::Error::other(error))
                    };
                }
                if available == 0 {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                let length = (available as usize).min(buffer.len());
                match output_read.read(&mut buffer[..length]) {
                    Ok(0) => return Ok(()),
                    Ok(bytes) => {
                        if let Err(TrySendError::Full(_)) = send.try_send(buffer[..bytes].to_vec()) {
                            overflowed.store(true, Ordering::Release);
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
                    Err(error) => return Err(error),
                }
            }
        });
        let mut result = Self {
            process: None,
            job: Some(job),
            console: Some(console),
            input: Some(input),
            reader: Some(reader),
            output,
            overflow,
            stopping,
            pending: Vec::new(),
            transcript: Vec::new(),
        };
        let attributes = Attributes::new(result.console.as_ref().ok_or("missing pseudoconsole")?.0)?;
        let executable = std::env::current_exe()?;
        let application: Vec<u16> = executable.as_os_str().encode_wide().chain([0]).collect();
        let mut command: Vec<u16> = format!(
            "\"{}\" --exact console_modes_worker --ignored --nocapture --test-threads=1",
            executable.display()
        )
        .encode_utf16()
        .chain([0])
        .collect();
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.lpAttributeList = attributes.pointer;
        let mut process = PROCESS_INFORMATION::default();
        unsafe {
            CreateProcessW(
                PCWSTR(application.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED,
                None,
                PCWSTR::null(),
                &startup.StartupInfo,
                &mut process,
            )?;
        }
        let process_handle = OwnedProcess(unsafe { OwnedHandle::from_raw_handle(process.hProcess.0) });
        let thread_handle = unsafe { OwnedHandle::from_raw_handle(process.hThread.0) };
        unsafe {
            AssignProcessToJobObject(
                handle(result.job.as_ref().ok_or("missing job")?),
                handle(&process_handle.0),
            )?
        };
        result.process = Some(process_handle);
        if unsafe { ResumeThread(handle(&thread_handle)) } == u32::MAX {
            return Err(windows::core::Error::from_thread().into());
        }
        Ok(result)
    }

    fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.input
            .as_mut()
            .ok_or("closed pseudoconsole input")?
            .write_all(bytes)?;
        Ok(())
    }

    fn record(&mut self, bytes: Vec<u8>) -> Result<()> {
        if bytes.len() > OUTPUT_LIMIT.saturating_sub(self.transcript.len()) {
            return Err("pseudoconsole output exceeded limit".into());
        }
        self.pending.extend(&bytes);
        self.transcript.extend(bytes);
        Ok(())
    }

    fn wait_for(&mut self, markers: &[&str], timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.overflow.load(Ordering::Acquire) {
                return Err("pseudoconsole output queue overflowed".into());
            }
            let ends: Option<Vec<_>> = markers
                .iter()
                .map(|marker| {
                    self.pending
                        .windows(marker.len())
                        .position(|part| part == marker.as_bytes())
                        .map(|position| position + marker.len())
                })
                .collect();
            if let Some(ends) = ends {
                self.pending.drain(..ends.into_iter().max().ok_or("empty marker list")?);
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "pseudoconsole timed out awaiting {markers:?}: {}",
                    String::from_utf8_lossy(&self.transcript)
                )
                .into());
            }
            match self.output.recv_timeout(Duration::from_millis(20)) {
                Ok(bytes) => self.record(bytes)?,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(error) => {
                    return Err(format!(
                        "pseudoconsole ended before {markers:?}: {error}: {}",
                        String::from_utf8_lossy(&self.transcript)
                    )
                    .into());
                }
            }
        }
    }

    fn finish(mut self) -> Result<Vec<u8>> {
        let process = &self.process.as_ref().ok_or("missing worker")?.0;
        if unsafe { WaitForSingleObject(handle(process), 5000) } != WAIT_OBJECT_0 {
            return Err("pseudoconsole worker did not exit".into());
        }
        let mut status = 1;
        unsafe { GetExitCodeProcess(handle(process), &mut status)? };
        if status != 0 {
            return Err(format!(
                "pseudoconsole worker exited {status}: {}",
                String::from_utf8_lossy(&self.transcript)
            )
            .into());
        }
        if self.active_processes()? != 0 {
            return Err("pseudoconsole job retained a process after worker exit".into());
        }
        self.close()?;
        while let Ok(bytes) = self.output.try_recv() {
            self.record(bytes)?;
        }
        Ok(std::mem::take(&mut self.transcript))
    }

    fn active_processes(&self) -> Result<u32> {
        let Some(job) = self.job.as_ref() else { return Ok(0) };
        let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        unsafe {
            QueryInformationJobObject(
                Some(handle(job)),
                JobObjectBasicAccountingInformation,
                (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of_val(&accounting) as u32,
                None,
            )?;
        }
        Ok(accounting.ActiveProcesses)
    }

    fn stop_job(&self) -> Result<()> {
        if self.active_processes()? == 0 {
            return Ok(());
        }
        unsafe { TerminateJobObject(handle(self.job.as_ref().ok_or("missing job")?), 1)? };
        let deadline = Instant::now() + DETACH;
        while self.active_processes()? != 0 {
            if Instant::now() >= deadline {
                return Err("owned pseudoconsole job did not become empty after termination".into());
            }
            thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        let cleanup = self.stop_job();
        drop(self.process.take());
        drop(self.job.take());
        drop(self.input.take());
        drop(self.console.take());
        self.stopping.store(true, Ordering::Release);
        let output = self.reader.take().map(|reader| reader.join());
        cleanup?;
        if let Some(output) = output {
            output.map_err(|_| "pseudoconsole reader panicked")??;
        }
        if self.overflow.load(Ordering::Acquire) {
            return Err("pseudoconsole output queue overflowed".into());
        }
        Ok(())
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        if let Err(error) = self.close() {
            eprintln!("owned ConPTY cleanup failed: {error}");
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Configuration {
    console: PathBuf,
    core: PathBuf,
    firmware: PathBuf,
    packed: PathBuf,
    initrd: PathBuf,
    checkpoint: PathBuf,
    failed_checkpoint: PathBuf,
    digest: String,
}

struct ConsoleChild(Child);
impl Drop for ConsoleChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = unsafe { WaitForSingleObject(handle(&self.0), 5000) };
        }
    }
}

fn console_mode(file: &File) -> windows::core::Result<CONSOLE_MODE> {
    let mut mode = CONSOLE_MODE::default();
    unsafe { GetConsoleMode(handle(file), &mut mode)? };
    Ok(mode)
}

fn run_console(
    command: &mut Command,
    phase: &str,
    input: &File,
    output: &File,
    original: [CONSOLE_MODE; 2],
) -> Result<ExitStatus> {
    println!("worker:starting:{phase}");
    io::stdout().flush()?;
    let mut child = ConsoleChild(
        command
            .stdin(Stdio::from(input.try_clone()?))
            .stdout(Stdio::from(output.try_clone()?))
            .stderr(Stdio::from(output.try_clone()?))
            .spawn()?,
    );
    let deadline = Instant::now() + STARTUP;
    let mut raw_observed = false;
    let raw_flags = ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT;
    let status = loop {
        let mode = console_mode(input)?;
        if !raw_observed && (mode & raw_flags).0 == 0 {
            raw_observed = true;
            io::stdout().write_all(format!("worker:raw:{phase} mode={}\n", mode.0).as_bytes())?;
            io::stdout().flush()?;
        }
        if let Some(status) = child.0.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            return Err(format!("console timed out in {phase}").into());
        }
        thread::sleep(Duration::from_millis(5));
    };
    if !raw_observed || console_mode(input)? != original[0] || console_mode(output)? != original[1] {
        return Err(format!("console modes were not entered and restored in {phase}").into());
    }
    println!("worker:modes:{phase} input={} output={}", original[0].0, original[1].0);
    Ok(status)
}

#[test]
#[ignore = "worker invoked only inside the parent-owned Windows pseudoconsole"]
fn console_modes_worker() -> Result<()> {
    let arguments = std::env::args().collect::<Vec<_>>();
    if !io::stdin().is_terminal()
        || !arguments.iter().any(|value| value == "--exact")
        || !arguments.iter().any(|value| value == "console_modes_worker")
    {
        return Err("invoke only the parent ConPTY acceptance test".into());
    }
    println!("worker:configuration");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let config: Configuration = serde_json::from_str(&line)?;
    let input = OpenOptions::new().read(true).write(true).open("CONIN$")?;
    let output = OpenOptions::new().read(true).write(true).open("CONOUT$")?;
    let baseline = console_mode(&input)? | ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT;
    unsafe { SetConsoleMode(handle(&input), baseline)? };
    let original = [baseline, console_mode(&output)?];
    let console = || {
        let mut command = Command::new(&config.console);
        command
            .arg("--module")
            .arg(&config.core)
            .arg("--disk")
            .arg(config.packed.join("disk.json"))
            .args(["--disk-sha256", &config.digest, "--timeout-seconds", "60"]);
        command
    };
    let boot = |command: &mut Command| {
        command
            .args(["boot", "--kernel"])
            .arg(&config.firmware)
            .arg("--initrd")
            .arg(&config.initrd)
            .args(["--memory-mib", "2"]);
    };
    let mut cold = console();
    cold.args(["--wait-for", "A64 ready", "--save"]).arg(&config.checkpoint);
    boot(&mut cold);
    assert!(run_console(&mut cold, "cold", &input, &output, original)?.success());
    assert!(fs::metadata(&config.checkpoint)?.len() > 0);
    println!("worker:finished:cold");
    let mut restore = console();
    restore.arg("restore").arg(&config.checkpoint);
    assert!(run_console(&mut restore, "restore", &input, &output, original)?.success());
    println!("worker:finished:restore");
    let mut failed = console();
    failed
        .args([
            "--wait-for",
            "A64 ready",
            "--expect",
            "unproduced acceptance marker",
            "--save",
        ])
        .arg(&config.failed_checkpoint);
    boot(&mut failed);
    assert!(!run_console(&mut failed, "error", &input, &output, original)?.success());
    assert_eq!(
        fs::metadata(&config.failed_checkpoint).err().map(|error| error.kind()),
        Some(io::ErrorKind::NotFound)
    );
    println!("worker:finished:error");
    println!("worker:done");
    io::stdout().flush()?;
    Ok(())
}

#[test]
#[ignore = "requires native Windows ConPTY, the pinned ARM64 core and A64 ready console firmware"]
fn native_windows_console_detaches_restores_and_preserves_console_modes() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let raw = directory.path().join("disk.raw");
    let initrd = directory.path().join("initrd");
    let packed = directory.path().join("packed");
    let mut disk = [0; 8192];
    disk[..4096].fill(b'D');
    fs::write(&raw, disk)?;
    fs::write(&initrd, [0])?;
    let config = Configuration {
        console: fs::canonicalize(
            SystemEnv
                .var_os("SANDBOX_CONSOLE_NATIVE")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_trogon-sandbox-console"))),
        )?,
        core: fs::canonicalize(SystemEnv.var_os("SANDBOX_ARM64_CORE").ok_or("missing core")?)?,
        firmware: fs::canonicalize(
            SystemEnv
                .var_os("SANDBOX_ARM64_FIRMWARE")
                .ok_or("missing A64 ready firmware")?,
        )?,
        digest: hex::encode(pack_raw_disk(&raw, &packed, 4096)?),
        packed,
        initrd,
        checkpoint: directory.path().join("cold.checkpoint"),
        failed_checkpoint: directory.path().join("failed.checkpoint"),
    };
    let mut terminal = Terminal::start()?;
    terminal.wait_for(&["worker:configuration"], STARTUP)?;
    let mut configuration = serde_json::to_vec(&config)?;
    // Cooked CONIN$ completes the configuration line on carriage return.
    configuration.push(b'\r');
    terminal.send(&configuration)?;
    let mut detaches = Vec::new();
    for (phase, input, expected, error) in [
        ("cold", &b"ab"[..], "AB", None),
        ("restore", &b"xz"[..], "XZ", None),
        (
            "error",
            &b""[..],
            "",
            Some("guest halted before the expected output appeared"),
        ),
    ] {
        let raw = format!("worker:raw:{phase}");
        terminal.wait_for(&[PROMPT, &raw], STARTUP)?;
        if !input.is_empty() {
            terminal.send(input)?;
            terminal.wait_for(&[expected], DETACH)?;
        }
        let start = Instant::now();
        terminal.send(&[0x1d])?;
        let finished = format!("worker:finished:{phase}");
        let mut markers = vec![finished.as_str()];
        if let Some(error) = error {
            markers.push(error);
        }
        terminal.wait_for(&markers, DETACH)?;
        detaches.push(serde_json::json!({"phase":phase,"milliseconds":start.elapsed().as_millis()}));
    }
    terminal.wait_for(&["worker:done"], DETACH)?;
    let transcript = terminal.finish()?;
    println!(
        "native_windows_terminal_receipt={}",
        serde_json::json!({"status":"pass","detaches":detaches,"checkpoint_bytes":fs::metadata(&config.checkpoint)?.len(),"failed_checkpoint_absent":!config.failed_checkpoint.exists(),"transcript":String::from_utf8_lossy(&transcript)})
    );
    Ok(())
}
