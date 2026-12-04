//! Operator-provided fixtures exercise the real core ABI without redistributing images.
use sha2::{Digest as _, Sha256};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;
use trogon_std::env::{ReadEnv, SystemEnv};

use std::collections::BTreeMap;
use std::error::Error;
use std::fs::{File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, TcpStream};
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use trogon_sandbox_wasm_machine::{ColdBoot, Initrd, Machine, MachineDisposition, MachineLimits, Runtime, SparseDisk};
use zeroize::Zeroizing;

use crate::control_bridge::ControlBridge;
use trogon_sandbox_wasm_machine::{packed_disk, read_limited};

type TestResult = Result<(), Box<dyn Error>>;

struct UartTrace {
    file: File,
    remaining: usize,
}

impl UartTrace {
    fn open() -> Result<Option<Self>, Box<dyn Error>> {
        let Some(directory) = SystemEnv.var_os("SANDBOX_UART_TRACE_DIR") else {
            return Ok(None);
        };
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = PathBuf::from(directory).join(format!(
            "uart-{}-{}.bin",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            options.mode(0o600);
        }
        let file = options.open(&path)?;
        eprintln!("UART trace: {} (at most 4 MiB)", path.display());
        Ok(Some(Self {
            file,
            remaining: 4 << 20,
        }))
    }

    fn append(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let keep = bytes.len().min(self.remaining);
        self.file.write_all(&bytes[..keep])?;
        self.remaining -= keep;
        Ok(())
    }
}

fn retain_failure_checkpoint(machine: &mut Machine) {
    let Some(directory) = SystemEnv.var_os("SANDBOX_FAILURE_CHECKPOINT_DIR") else {
        return;
    };
    let save = || -> TestResult {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = PathBuf::from(directory).join(format!(
            "failure-{}-{}.checkpoint",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let checkpoint = Zeroizing::new(machine.checkpoint()?);
        if checkpoint.len() > 512 << 20 {
            return Err("failure checkpoint exceeds 512 MiB".into());
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        file.write_all(&checkpoint)?;
        file.sync_all()?;
        eprintln!("Failure checkpoint: {}", path.display());
        Ok(())
    };
    if let Err(error) = save() {
        eprintln!("Failure checkpoint capture failed: {error}");
    }
}

fn await_console(machine: &mut Machine, bridge: &mut ControlBridge, receipt: &str) -> TestResult {
    await_receipt(machine, receipt, |machine| Ok(bridge.tick(machine)?))
}

fn await_receipt(machine: &mut Machine, receipt: &str, tick: impl FnMut(&mut Machine) -> TestResult) -> TestResult {
    wait_for_uart(machine, receipt, Duration::from_secs(90), tick)
}

fn wait_for_uart(
    machine: &mut Machine,
    receipt: &str,
    limit: Duration,
    mut tick: impl FnMut(&mut Machine) -> TestResult,
) -> TestResult {
    let start = Instant::now();
    let mut trace = UartTrace::open()?;
    let mut output = Vec::new();
    let mut total = 0u64;
    while start.elapsed() < limit {
        let batch = machine.step(NonZeroU32::new(300_000).ok_or("step budget")?)?;
        let captured = trace.as_mut().map_or(Ok(()), |trace| trace.append(&batch.console));
        total += batch.console.len() as u64;
        output.extend(batch.console.into_iter().filter(|b| *b != b'\r'));
        if output.windows(receipt.len()).any(|w| w == receipt.as_bytes()) {
            captured?;
            return Ok(());
        }
        if matches!(batch.disposition, MachineDisposition::Halted { .. }) {
            if let Err(error) = captured {
                eprintln!("UART trace write failed: {error}");
            }
            let failure = format!("guest halted at {}", machine.execution_location()?);
            retain_failure_checkpoint(machine);
            return Err(failure.into());
        }
        captured?;
        let discard = output.len().saturating_sub(receipt.len() - 1);
        output.drain(..discard);
        tick(machine)?;
    }
    let failure = format!(
        "timed out waiting for {receipt:?} after {total} UART bytes at {}",
        machine.execution_location()?
    );
    retain_failure_checkpoint(machine);
    Err(failure.into())
}

fn fixture_runtime(module: &Path) -> Result<Runtime, Box<dyn Error>> {
    let module = read_limited(module, 64 << 20)?;
    eprintln!("Darwin fixture module sha256:{}", hex::encode(Sha256::digest(&module)));
    Ok(Runtime::compile(
        &module,
        MachineLimits {
            memory_bytes: NonZeroUsize::new(u32::MAX as usize).ok_or("memory budget")?,
            fuel_per_operation: NonZeroU64::new(50_000_000_000).ok_or("fuel budget")?,
        },
    )?)
}

fn saved_state_fixture() -> Result<(Runtime, SparseDisk, Machine), Box<dyn Error>> {
    let dir = PathBuf::from(
        SystemEnv
            .var_os("SANDBOX_WASM_FIXTURES")
            .ok_or("missing fixture directory")?,
    );
    let core = PathBuf::from(
        SystemEnv
            .var_os("SANDBOX_ARM64_CORE")
            .ok_or("missing SANDBOX_ARM64_CORE")?,
    );
    let path = SystemEnv
        .var_os("SANDBOX_DIAGNOSTIC_CHECKPOINT")
        .ok_or("missing diagnostic checkpoint")?;
    let expected = hex::decode(SystemEnv.var("SANDBOX_DIAGNOSTIC_CHECKPOINT_SHA256")?)?;
    let checkpoint = Zeroizing::new(read_limited(Path::new(&path), 512 << 20)?);
    if expected.len() != 32 || Sha256::digest(&*checkpoint)[..] != expected {
        return Err("diagnostic checkpoint SHA-256 mismatch".into());
    }
    let runtime = fixture_runtime(&core)?;
    let disk = packed_disk::load(&dir.join("disk.json"))?;
    let guest = runtime.restore_checkpoint(disk.clone(), &checkpoint)?;
    Ok((runtime, disk, guest))
}

#[test]
#[ignore = "requires an operator-pinned failure checkpoint and its exact core/base disk; execution diagnostics only"]
fn first_party_wasmtime_saved_state_execution_diagnostic() -> TestResult {
    let (_, _, mut guest) = saved_state_fixture()?;
    let budget = NonZeroU32::new(300_000).ok_or("diagnostic step budget")?;
    let mut locations = BTreeMap::<u64, u32>::new();
    let (mut runnable, mut idle, mut halted) = (0_u32, 0_u32, 0_u32);
    for index in 0..100 {
        let batch = guest.step(budget)?;
        let location = guest.execution_location()?;
        eprintln!(
            "saved-state diagnostic batch={} pc={:#018x} retired={} disposition={:?}",
            index + 1,
            location.program_counter,
            location.instructions,
            batch.disposition,
        );
        *locations.entry(location.program_counter).or_default() += 1;
        match batch.disposition {
            MachineDisposition::Runnable => runnable += 1,
            MachineDisposition::Idle => idle += 1,
            MachineDisposition::Halted { .. } => {
                halted += 1;
                break;
            }
        }
    }
    for (pc, count) in locations {
        eprintln!("saved-state diagnostic pc={pc:#018x} samples={count}");
    }
    eprintln!("saved-state diagnostic dispositions runnable={runnable} idle={idle} halted={halted}");
    Ok(())
}

#[test]
#[ignore = "requires an operator-pinned failure checkpoint; captures one fixed restored execution batch"]
fn first_party_wasmtime_saved_state_single_batch_checkpoint() -> TestResult {
    let directory = SystemEnv
        .var_os("SANDBOX_SINGLE_BATCH_CHECKPOINT_DIR")
        .ok_or("missing capture directory")?;
    let (_, _, mut guest) = saved_state_fixture()?;
    let batch = guest.step(NonZeroU32::new(300_000).ok_or("single-batch step budget")?)?;
    let location = guest.execution_location()?;
    if matches!(batch.disposition, MachineDisposition::Halted { .. }) {
        return Err(format!(
            "single-batch capture halted pc={:#018x} retired={}",
            location.program_counter, location.instructions,
        )
        .into());
    }
    let checkpoint = Zeroizing::new(guest.checkpoint()?);
    if checkpoint.len() > 512 << 20 {
        return Err("single-batch checkpoint exceeds 512 MiB".into());
    }
    let path = PathBuf::from(directory).join(format!("after-one-batch-{}.checkpoint", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    file.write_all(&checkpoint)?;
    file.sync_all()?;
    eprintln!(
        "single-batch capture pc={:#018x} retired={} checkpoint={}",
        location.program_counter,
        location.instructions,
        path.display(),
    );
    Ok(())
}

#[test]
#[ignore = "requires an operator-pinned failure checkpoint; restored-state functional probe, not cold acceptance"]
fn first_party_wasmtime_restored_state_shell_file_probe() -> TestResult {
    let (runtime, disk, mut guest) = saved_state_fixture()?;
    let mut retry = Instant::now();
    wait_for_uart(&mut guest, "\nDarwin arm64\n", Duration::from_secs(90), |machine| {
        if Instant::now() >= retry {
            machine.write_console(b"\runame -s -m\r")?;
            retry = Instant::now() + Duration::from_secs(4);
        }
        Ok(())
    })?;
    let checksum = "\n2747902096 16 /tmp/first-party-wasmtime-state\n";
    guest.write_console(b"printf 'Goodbye, World!\\n' >/tmp/first-party-wasmtime-state && sync && cksum /tmp/first-party-wasmtime-state\r")?;
    await_receipt(&mut guest, checksum, |_| Ok(()))?;
    let saved = Zeroizing::new(guest.checkpoint()?);
    drop(guest);
    let mut restored = runtime.restore_checkpoint(disk, &saved)?;
    restored.write_console(b"\rcksum /tmp/first-party-wasmtime-state\r")?;
    await_receipt(&mut restored, checksum, |_| Ok(()))
}

#[test]
#[ignore = "requires operator-provided Darwin boot assets and the compiled first-party core"]
fn first_party_wasmtime_cold_shell_persists_a_file() -> TestResult {
    let dir = PathBuf::from(
        SystemEnv
            .var_os("SANDBOX_WASM_FIXTURES")
            .ok_or("missing fixture directory")?,
    );
    let core = PathBuf::from(
        SystemEnv
            .var_os("SANDBOX_ARM64_CORE")
            .ok_or("missing SANDBOX_ARM64_CORE")?,
    );
    let runtime = fixture_runtime(&core)?;
    let disk = packed_disk::load(&dir.join("disk.json"))?;
    let mut guest = runtime.cold_boot(
        disk.clone(),
        ColdBoot {
            memory_mib: NonZeroU32::new(512).ok_or("memory budget")?,
            kernel: &read_limited(&dir.join("kernel"), 256 << 20)?,
            initrd: Initrd::Gzip(&read_limited(&dir.join("initrd.cpio.gz"), 512 << 20)?),
            arguments: "serial=3 rd=disk0s2 -s",
        },
    )?;
    let mut retry = Instant::now();
    wait_for_uart(&mut guest, "\nDarwin arm64\n", Duration::from_secs(600), |machine| {
        if Instant::now() >= retry {
            machine.write_console(b"\runame -s -m\r")?;
            retry = Instant::now() + Duration::from_secs(4);
        }
        Ok(())
    })?;
    let checksum = "\n2747902096 16 /tmp/first-party-wasmtime-state\n";
    guest.write_console(b"printf 'Goodbye, World!\\n' >/tmp/first-party-wasmtime-state && sync && cksum /tmp/first-party-wasmtime-state\r")?;
    await_receipt(&mut guest, checksum, |_| Ok(()))?;
    let saved = guest.checkpoint()?;
    drop(guest);
    let mut restored = runtime.restore_checkpoint(disk, &saved)?;
    restored.write_console(b"\rcksum /tmp/first-party-wasmtime-state\r")?;
    await_receipt(&mut restored, checksum, |_| Ok(()))
}

#[test]
#[ignore = "invoked by the Chromium Darwin checkpoint exchange"]
fn exchange_darwin_checkpoint() -> TestResult {
    let dir = PathBuf::from(SystemEnv.var("SANDBOX_WASM_FIXTURES")?);
    let disk = packed_disk::load(&dir.join("disk.json"))?;
    let cold_only = SystemEnv.var_os("SANDBOX_FIRST_PARTY_COLD").as_deref() == Some(std::ffi::OsStr::new("1"));
    let module = if cold_only {
        PathBuf::from(
            SystemEnv
                .var_os("SANDBOX_ARM64_CORE")
                .ok_or("missing SANDBOX_ARM64_CORE")?,
        )
    } else {
        dir.join("runtime.wasm")
    };
    let runtime = fixture_runtime(&module)?;
    let input = PathBuf::from(SystemEnv.var("SANDBOX_CHECKPOINT_IN")?);
    let mut guest = runtime.restore_checkpoint(disk, &read_limited(&input, 512 << 20)?)?;
    let (file, checksum) = if cold_only {
        ("/tmp/first-party-browser-state", "4134529375 20")
    } else {
        ("/tmp/portable-state", "2747902096 16")
    };
    guest.write_console(format!("\rcksum {file}\r").as_bytes())?;
    await_receipt(&mut guest, &format!("\n{checksum} {file}\n"), |_| Ok(()))?;
    guest.write_console(format!("printf 'managed-update' >{file} && sync && cat {file} && echo\r").as_bytes())?;
    await_receipt(&mut guest, "\nmanaged-update\n", |_| Ok(()))?;
    std::fs::write(SystemEnv.var("SANDBOX_CHECKPOINT_OUT")?, guest.checkpoint()?)?;
    Ok(())
}

#[test]
#[ignore = "requires SANDBOX_WASM_FIXTURES with a shell-ready ARM64 boot snapshot"]
fn restored_guest_uses_one_time_bootstrap_and_reverse_stream() -> TestResult {
    let dir = PathBuf::from(SystemEnv.var("SANDBOX_WASM_FIXTURES")?);
    let disk = packed_disk::load(&dir.join("disk.json"))?;
    let runtime = fixture_runtime(&dir.join("runtime.wasm"))?;
    let mut machine = runtime.restore_boot_snapshot(disk, &read_limited(&dir.join("snapshot.kwsn"), 512 << 20)?)?;
    let mut sector = Zeroizing::new(vec![b'x'; 65536]);
    sector[..8].copy_from_slice(b"TRGCTL01");
    let mut bridge = ControlBridge::open(&mut machine, 8110, sector)?;
    machine.write_console(b"uname -s -m\r")?;
    await_console(&mut machine, &mut bridge, "\nDarwin arm64\n")?;

    machine.write_console(b"curl -sS --max-time 15 telnet://192.0.2.1:8111 </dev/null >/tmp/sector; wc -c </tmp/sector; head -c 8 /tmp/sector; printf '\\n'\r")?;
    await_console(&mut machine, &mut bridge, "65536\nTRGCTL01\n")?;
    machine.write_console(b"curl -s --max-time 5 telnet://192.0.2.1:8111 </dev/null >/tmp/again; if [ ! -s /tmp/again ]; then printf '%s%s\\n' second refused; fi\r")?;
    await_console(&mut machine, &mut bridge, "\nsecondrefused\n")?;

    let port = bridge.port()?;
    let client = thread::spawn(move || -> std::io::Result<()> {
        let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
        socket.set_read_timeout(Some(Duration::from_secs(60)))?;
        let mut msg = [0_u8; 4];
        socket.read_exact(&mut msg)?;
        if msg != *b"ping" {
            return Err(std::io::Error::other("unexpected guest request"));
        }
        socket.write_all(b"pong")?;
        Ok(())
    });
    machine.write_console(
        b"printf ping | curl -sS --max-time 30 telnet://192.0.2.1:8110 >/tmp/reply; cat /tmp/reply; printf '\\n'\r",
    )?;
    await_console(&mut machine, &mut bridge, "\npong\n")?;
    client.join().map_err(|_| "loopback peer failed")??;
    Ok(())
}
