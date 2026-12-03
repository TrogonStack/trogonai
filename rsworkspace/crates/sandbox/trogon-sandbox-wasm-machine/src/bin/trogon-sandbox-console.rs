use std::io::{self, IsTerminal as _, Read as _, Write as _};
use std::num::{NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use trogon_sandbox_wasm_machine::{ArtifactError, Machine, MachineAssets, MachineDisposition, MachineError};

#[path = "console/relay.rs"]
mod relay;
use relay::{Destination, Relay, RelayError};

#[derive(Parser)]
#[command(version, about = "Run an ARM64 guest on the local serial console")]
struct Cli {
    #[command(subcommand)]
    start: Start,
    /// WebAssembly machine core. Defaults to the core beside this executable.
    #[arg(long, global = true)]
    module: Option<PathBuf>,
    /// Packed disk manifest.
    #[arg(long)]
    disk: PathBuf,
    /// Expected SHA-256 of the packed disk, as printed by the disk packer.
    #[arg(long)]
    disk_sha256: String,
    /// Attach the guest Metal compute device using a native hardware adapter.
    #[arg(long)]
    metal: bool,
    /// Connect the guest NIC to this Wisp relay. Plain ws is restricted to loopback.
    #[arg(long)]
    wisp: Option<String>,
    /// Allow a guest TCP connection to this exact host and port. Repeat for other destinations.
    #[arg(long, requires = "wisp", value_name = "HOST:PORT")]
    allow_tcp: Vec<Destination>,
    /// Origin header to send when the relay requires it.
    #[arg(long, requires = "wisp")]
    wisp_origin: Option<String>,
    /// Start forwarding stdin after this literal UART output.
    #[arg(long, value_parser = marker)]
    wait_for: Option<String>,
    /// Finish successfully upon receiving this literal UART output.
    #[arg(long, value_parser = marker)]
    expect: Option<String>,
    /// Maximum running time in seconds. Verification defaults to 120.
    #[arg(long)]
    timeout_seconds: Option<NonZeroU64>,
    /// Write a new, private checkpoint on successful completion.
    #[arg(long)]
    save: Option<PathBuf>,
}

fn marker(value: &str) -> Result<String, String> {
    if value.is_empty() || value.len() > 4096 {
        return Err("expected 1 to 4096 bytes".into());
    }
    Ok(value.into())
}

#[derive(Subcommand)]
enum Start {
    /// Boot a kernel or firmware image with its initial RAM disk.
    Boot {
        #[arg(long)]
        kernel: PathBuf,
        #[arg(long)]
        initrd: PathBuf,
        #[arg(long, default_value = "512")]
        memory_mib: NonZeroU32,
        #[arg(long, default_value = "", allow_hyphen_values = true)]
        boot_args: String,
    },
    /// Resume a checkpoint that matches the selected module and packed disk.
    Restore { checkpoint: PathBuf },
}

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Asset(#[from] ArtifactError),
    #[error(transparent)]
    Machine(#[from] MachineError),
    #[error(transparent)]
    Relay(#[from] RelayError),
    #[error("close guest network streams before saving a checkpoint")]
    NetworkBusy,
    #[error("timed out waiting for the guest console")]
    Timeout,
    #[error("guest halted with reason {0} at {1}")]
    Halt(u64, trogon_sandbox_wasm_machine::ExecutionLocation),
    #[error("guest halted before the expected output appeared")]
    MissingOutput,
    #[error("piped console verification requires --expect")]
    ExpectRequired,
    #[error("checkpoint destination already exists")]
    Exists,
}

// Preserve just enough trailing bytes to recognize a marker spanning two UART drains.
struct Marker {
    bytes: Vec<u8>,
    tail: Vec<u8>,
}
impl Marker {
    fn new(s: &str) -> Self {
        Self {
            bytes: s.as_bytes().to_vec(),
            tail: Vec::new(),
        }
    }
    fn match_end(&mut self, output: &[u8]) -> Option<usize> {
        if output.is_empty() {
            return None;
        }
        let previous = self.tail.len();
        self.tail.extend_from_slice(output);
        let matched = self
            .tail
            .windows(self.bytes.len())
            .position(|w| w == self.bytes)
            .map(|start| start + self.bytes.len() - previous);
        let discard = self.tail.len().saturating_sub(self.bytes.len() - 1);
        self.tail.drain(..discard);
        matched
    }
}

#[cfg(any(target_os = "linux", target_vendor = "apple"))]
struct TerminalMode(rustix::termios::Termios);
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
impl TerminalMode {
    fn enter() -> io::Result<Self> {
        use rustix::termios::{OptionalActions, tcgetattr, tcsetattr};
        let original = tcgetattr(io::stdin())?;
        let mut raw = original.clone();
        raw.make_raw();
        tcsetattr(io::stdin(), OptionalActions::Now, &raw)?;
        Ok(Self(original))
    }
}
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
impl Drop for TerminalMode {
    fn drop(&mut self) {
        let _ = rustix::termios::tcsetattr(io::stdin(), rustix::termios::OptionalActions::Now, &self.0);
    }
}

#[cfg(windows)]
struct TerminalMode(windows::Win32::System::Console::CONSOLE_MODE);

#[cfg(windows)]
impl TerminalMode {
    fn enter() -> io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{
            Foundation::HANDLE,
            System::Console::{
                CONSOLE_MODE, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, GetConsoleMode,
                SetConsoleMode,
            },
        };
        let stdin = io::stdin();
        let handle = HANDLE(stdin.as_raw_handle());
        let mut previous = CONSOLE_MODE::default();
        unsafe {
            GetConsoleMode(handle, &mut previous)?;
            let next = previous & !(ENABLE_PROCESSED_INPUT | ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT);
            SetConsoleMode(handle, next)?;
        }
        Ok(Self(previous))
    }
}

#[cfg(windows)]
impl Drop for TerminalMode {
    fn drop(&mut self) {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{Foundation::HANDLE, System::Console::SetConsoleMode};
        let _ = unsafe { SetConsoleMode(HANDLE(io::stdin().as_raw_handle()), self.0) };
    }
}

fn input() -> io::Result<Receiver<io::Result<Vec<u8>>>> {
    let (sender, receiver) = sync_channel(1);
    std::thread::Builder::new()
        .name("console-input".into())
        .spawn(move || {
            let mut input = io::stdin().lock();
            let mut buffer = [0u8; 4096];
            loop {
                match input.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        if sender.send(Ok(buffer[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        let _ = sender.send(Err(e));
                        break;
                    }
                }
            }
        })?;
    Ok(receiver)
}

fn session(machine: &mut Machine, cli: &Cli, interactive: bool, mut relay: Option<&mut Relay>) -> Result<(), Error> {
    let timeout = cli
        .timeout_seconds
        .map(NonZeroU64::get)
        .or_else(|| cli.expect.as_ref().map(|_| 120))
        .map(Duration::from_secs);
    let started = Instant::now();
    let mut ready = cli.wait_for.as_deref().map(Marker::new);
    let mut expected = cli.expect.as_deref().map(Marker::new);
    #[cfg(any(windows, target_os = "linux", target_vendor = "apple"))]
    let mut _terminal = None;
    let mut receiver = None;
    let steps = NonZeroU32::new(300_000).ok_or(ArtifactError::Configuration)?;
    let mut stdout = io::stdout().lock();
    loop {
        if timeout.is_some_and(|t| started.elapsed() >= t) {
            return Err(Error::Timeout);
        }
        let batch = machine.step(steps)?;
        if let Some(relay) = relay.as_deref_mut() {
            machine.poll_network(started.elapsed().as_secs_f64() * 1000.0)?;
            for _ in 0..64 {
                if !relay.ready() {
                    break;
                }
                let Some(frame) = machine.receive_frame()? else { break };
                if let Some(response) = relay.guest(&frame)? {
                    machine.send_frame(&response)?;
                }
            }
            relay.poll(machine)?;
        }
        if !batch.console.is_empty() {
            stdout.write_all(&batch.console)?;
            stdout.flush()?;
        }
        let active = if let Some(marker) = &mut ready {
            if let Some(end) = marker.match_end(&batch.console) {
                ready = None;
                &batch.console[end..]
            } else {
                &[]
            }
        } else {
            batch.console.as_slice()
        };
        if expected.as_mut().is_some_and(|m| m.match_end(active).is_some()) {
            return Ok(());
        }
        if let MachineDisposition::Halted { reason } = batch.disposition {
            if reason != 0 {
                return Err(Error::Halt(reason, machine.execution_location()?));
            }
            return if ready.is_none() && expected.is_none() {
                Ok(())
            } else {
                Err(Error::MissingOutput)
            };
        }
        if ready.is_none() {
            let input = if let Some(active) = receiver.as_ref() {
                active
            } else {
                #[cfg(any(windows, target_os = "linux", target_vendor = "apple"))]
                {
                    _terminal = interactive.then(TerminalMode::enter).transpose()?;
                }
                if interactive {
                    eprintln!("Press Ctrl-] to leave the guest console.");
                }
                receiver.insert(input()?)
            };
            match input.try_recv() {
                Ok(Ok(bytes)) => {
                    if interactive && let Some(end) = bytes.iter().position(|b| *b == 0x1d) {
                        machine.write_console(&bytes[..end])?;
                        return if expected.is_some() {
                            Err(Error::MissingOutput)
                        } else {
                            Ok(())
                        };
                    }
                    machine.write_console(&bytes)?;
                }
                Ok(Err(e)) => return Err(e.into()),
                Err(TryRecvError::Disconnected) if interactive && expected.is_none() => return Ok(()),
                Err(_) => {}
            }
        }
        if matches!(batch.disposition, MachineDisposition::Idle) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn save(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

fn run(cli: Cli) -> Result<(), Error> {
    let interactive = io::stdin().is_terminal();
    if !interactive && cli.expect.is_none() {
        return Err(Error::ExpectRequired);
    }
    if let Some(path) = &cli.save
        && path.try_exists()?
    {
        return Err(Error::Exists);
    }
    let module = match &cli.module {
        Some(path) => path.clone(),
        None => std::env::current_exe()?.with_file_name("trogon-sandbox-arm64-core.wasm"),
    };
    let digest = cli.disk_sha256.strip_prefix("sha256:").unwrap_or(&cli.disk_sha256);
    let assets = MachineAssets::load(&module, &cli.disk, digest)?;
    let assets = if cli.metal { assets.with_metal() } else { assets };
    let mut machine = match &cli.start {
        Start::Boot {
            kernel,
            initrd,
            memory_mib,
            boot_args,
        } => assets.cold_boot(kernel, initrd, *memory_mib, boot_args)?,
        Start::Restore { checkpoint } => assets.restore(checkpoint)?,
    };
    let mut relay = cli
        .wisp
        .as_deref()
        .map(|endpoint| Relay::open(endpoint, &cli.allow_tcp, cli.wisp_origin.as_deref()))
        .transpose()?;
    if relay.is_some() {
        machine.enable_network()?;
        machine.send_frame(&[3, 0, 0, 0, 0, 1, 0, 0, 0])?;
    }
    session(&mut machine, &cli, interactive, relay.as_mut())?;
    if let Some(path) = &cli.save {
        if relay.as_ref().is_some_and(Relay::busy) {
            return Err(Error::NetworkBusy);
        }
        save(path, &machine.checkpoint()?)?;
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("console: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_across_uart_batches_preserves_the_next_marker() -> io::Result<()> {
        let mut ready = Marker::new("ready");
        assert_eq!(ready.match_end(b"not rea"), None);
        let output = b"dy> first";
        let end = ready
            .match_end(output)
            .ok_or_else(|| io::Error::other("missing readiness"))?;
        let mut expected = Marker::new("first line");
        assert_eq!(expected.match_end(&output[end..]), None);
        assert_eq!(expected.match_end(b" line\n"), Some(5));
        Ok(())
    }

    #[test]
    fn saved_checkpoints_are_private_and_preserve_existing_destinations() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state");
        save(&path, b"first")?;
        assert!(matches!(save(&path, b"second"), Err(e) if e.kind() == io::ErrorKind::AlreadyExists));
        assert_eq!(std::fs::read(&path)?, b"first");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
        }
        Ok(())
    }
}
