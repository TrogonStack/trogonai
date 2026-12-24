mod boot_diagnostic;
mod command_output;
mod control_bridge;
mod managed_snapshot;

#[cfg(test)]
mod fixture_tests;
#[cfg(test)]
mod lifetime_tests;

use std::fs::File;
use std::io::{self, BufRead as _, Read as _, Write as _};
use std::net::Ipv4Addr;
use std::num::{NonZeroU16, NonZeroU32};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver};
use std::thread;

use clap::Parser as _;
use trogon_sandbox_wasm_machine::{
    ArtifactError, Machine, MachineAssets, MachineDisposition, MachineError, ManagedTemplate, read_limited,
};
use zeroize::Zeroizing;

#[derive(clap::Parser)]
struct Args {
    /// Verify the supplied core, disk, boot assets and limits before scheduling a lease.
    #[arg(long, conflicts_with_all = ["control_disk", "state_dir"])]
    doctor: bool,
    #[arg(long)]
    module: PathBuf,
    #[arg(long)]
    kernel: PathBuf,
    #[arg(long)]
    initrd: PathBuf,
    #[arg(long)]
    disk: PathBuf,
    #[arg(long)]
    disk_sha256: String,
    /// Create a private kernel template before the first user instruction.
    #[arg(long, conflicts_with_all = ["doctor", "control_disk", "state_dir", "disk_snapshot", "snapshot_dir", "ram_template"])]
    prepare_ram_template: Option<PathBuf>,
    #[arg(long, requires = "ram_template_sha256", conflicts_with = "disk_snapshot")]
    ram_template: Option<PathBuf>,
    #[arg(long, requires = "ram_template")]
    ram_template_sha256: Option<String>,
    #[arg(long)]
    disk_snapshot: Option<PathBuf>,
    #[arg(long)]
    snapshot_dir: Option<PathBuf>,
    #[arg(long, required_unless_present_any = ["doctor", "prepare_ram_template"])]
    control_disk: Option<PathBuf>,
    #[arg(long, required_unless_present_any = ["doctor", "prepare_ram_template"])]
    state_dir: Option<PathBuf>,
    #[arg(long, default_value = "")]
    boot_args: String,
    #[arg(long, default_value = "1")]
    cpus: NonZeroU32,
    #[arg(long, default_value = "512")]
    memory_mib: NonZeroU32,
    /// Native guests have a static address. Emulated interfaces use DHCP.
    #[arg(long, default_value = "192.0.2.2")]
    guest_ipv4: Ipv4Addr,
    #[arg(long, default_value = "8110")]
    guest_agent_port: NonZeroU16,
    #[arg(env = "TROGON_SANDBOX_WASM_BOOT_DIAGNOSTICS", hide = true)]
    boot_diagnostics: Option<String>,
}

#[derive(Debug, thiserror::Error)]
enum HostError {
    #[error("command output encoding failed: {0}")]
    Output(#[from] serde_json::Error),
    #[error("host I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("machine failed: {0}")]
    Machine(#[from] MachineError),
    #[error(transparent)]
    Asset(#[from] ArtifactError),
    #[error("invalid bootstrap sector")]
    Bootstrap,
    #[error("invalid or unsupported machine configuration")]
    Configuration,
    #[error("invalid control network frame")]
    NetworkProtocol,
    #[error("machine halted with reason {0} at {1}")]
    Halted(u64, trogon_sandbox_wasm_machine::ExecutionLocation),
}

fn supervise(state_dir: &Path) -> Result<(Option<File>, Receiver<managed_snapshot::SnapshotCommandInput>), HostError> {
    let lock = match File::open(state_dir.join("owner.lock")) {
        Ok(lock) => {
            fs2::FileExt::lock_shared(&lock)?;
            Some(lock)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::Builder::new().name("worker-lifetime".into()).spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let mut line = Vec::new();
            match (&mut input).take(4097).read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) if line.len() <= 4096 && line.last() == Some(&b'\n') => {
                    let Ok(command) = serde_json::from_slice(&line) else {
                        break;
                    };
                    if sender.try_send(command).is_err() {
                        break;
                    }
                }
                _ => break,
            }
        }
        std::process::exit(0)
    })?;
    Ok((lock, receiver))
}

fn assets(args: &Args) -> Result<MachineAssets, HostError> {
    if args.cpus.get() != 1 || args.guest_agent_port.get() == u16::MAX || args.memory_mib.get() > 2048 {
        return Err(HostError::Configuration);
    }
    Ok(MachineAssets::load(&args.module, &args.disk, &args.disk_sha256)?)
}

fn template(args: &Args) -> Result<ManagedTemplate, HostError> {
    Ok(ManagedTemplate::load(
        assets(args)?,
        &args.kernel,
        &args.initrd,
        args.memory_mib,
        &args.boot_args,
    )?)
}

fn prepare_template(args: &Args, path: &Path) -> Result<(), HostError> {
    let bytes = template(args)?.prepare()?;
    let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or(HostError::Configuration)?)?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|error| error.error)?;
    Ok(())
}

fn load_machine(args: &Args) -> Result<Machine, HostError> {
    let mut machine = match (&args.ram_template, &args.ram_template_sha256) {
        (Some(path), Some(pin)) if args.disk_snapshot.is_none() => template(args)?.restore(path, pin)?,
        (None, None) => {
            assets(args)?.cold_boot_managed(&args.kernel, &args.initrd, args.memory_mib, &args.boot_args)?
        }
        _ => return Err(HostError::Configuration),
    };
    machine.verify_managed_abi()?;
    if let Some(path) = &args.disk_snapshot {
        let overlay = Zeroizing::new(read_limited(path, 160 << 20)?);
        machine.restore_disk_checkpoint(&overlay)?;
    }
    Ok(machine)
}

fn run(args: &Args) -> Result<(), HostError> {
    if let Some(path) = &args.prepare_ram_template {
        return prepare_template(args, path);
    }
    if args.doctor {
        let mut machine = load_machine(args)?;
        let snapshots = machine.supports_disk_checkpoints() && machine.disk_checkpoint().is_ok();
        command_output::doctor(snapshots)?;
        return Ok(());
    }
    let (_lock, commands) = supervise(args.state_dir.as_deref().ok_or(HostError::Configuration)?)?;
    let sector = Zeroizing::new(read_limited(
        args.control_disk.as_deref().ok_or(HostError::Configuration)?,
        65536,
    )?);
    if sector.len() != 65536 || !sector.starts_with(b"TRGCTL01") {
        return Err(HostError::Bootstrap);
    }
    let mut machine = load_machine(args)?;
    let mut bridge = control_bridge::ControlBridge::open(&mut machine, args.guest_agent_port.get(), sector)?;
    let mut diagnostic = boot_diagnostic::BootDiagnostic::new(args.boot_diagnostics.as_deref() == Some("1"));
    bridge.enable_diagnostics(diagnostic.enabled());
    let diagnostic_epoch = std::time::Instant::now();
    command_output::running(bridge.port()?)?;
    let steps = NonZeroU32::new(150_000).ok_or(HostError::Configuration)?;
    loop {
        if let Ok(command) = commands.try_recv() {
            managed_snapshot::capture(&mut machine, args.snapshot_dir.as_deref(), command);
        }
        let batch = machine.step(steps)?;
        bridge.tick(&mut machine)?;
        if diagnostic.enabled() {
            diagnostic.observe_console(&batch.console);
            if let Some(record) = diagnostic.record_observing(
                diagnostic_epoch.elapsed(),
                machine.execution_location().ok().map(|location| location.instructions),
                batch.disposition,
                bridge.counters(),
                || machine.boot_observation(),
            )? {
                let _ = writeln!(io::stderr().lock(), "TROGON_WASM_BOOT_DIAGNOSTIC {record}");
            }
        }
        match batch.disposition {
            MachineDisposition::Halted { reason } => {
                return Err(HostError::Halted(reason, machine.execution_location()?));
            }
            MachineDisposition::Idle => thread::sleep(std::time::Duration::from_millis(1)),
            MachineDisposition::Runnable => {}
        }
    }
}

fn main() -> ExitCode {
    let args = Args::parse();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if args.doctor {
                if let Err(output_error) = command_output::unavailable(&e) {
                    command_output::failure(&output_error);
                }
            } else {
                command_output::failure(&e);
            }
            ExitCode::FAILURE
        }
    }
}
