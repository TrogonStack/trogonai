#![cfg(any(target_os = "linux", target_os = "macos"))]

use super::*;
use crate::cpu_budget::CaptureBudget;
use crate::{
    CpuStop,
    preflight::Backend,
    runtime::{host_publication, host_restore},
};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex as AsyncMutex, watch};

const WATCHDOG: Duration = Duration::from_secs(30);
const CPU_LIMIT: Duration = Duration::from_secs(1);
const STARVATION_CPU: Duration = Duration::from_secs(2);

#[derive(Debug)]
enum Observation {
    CpuStopped { reason: CpuStop, last_cpu: Duration },
    Starved { cpu: Duration },
    Inconclusive { stage: Stage },
}

#[derive(Debug)]
enum Stage {
    ChildIdentity,
    LookupsDidNotEnter,
    ChildStoppedBeforeContention,
    NoCpuThresholdOrStop,
    CpuSampleUnavailable,
}

struct MonitoredChild {
    clock: oracle::Clock,
    stop: watch::Receiver<Option<CpuStop>>,
}

fn observe_while_gate_is_held(
    store: Store,
    ready: mpsc::Sender<()>,
    child: mpsc::Receiver<MonitoredChild>,
    lookups: mpsc::Receiver<usize>,
) -> Result<Observation> {
    let deadline = Instant::now() + WATCHDOG;
    let _gate = store
        .gate
        .lock()
        .map_err(|_| anyhow::anyhow!("fixture store gate poisoned"))?;
    ready.send(())?;
    let Ok(child) = child.recv_timeout(deadline.saturating_duration_since(Instant::now())) else {
        return Ok(Observation::Inconclusive {
            stage: Stage::ChildIdentity,
        });
    };
    let mut entered = [false; 2];
    for _ in 0..2 {
        let Ok(index) = lookups.recv_timeout(deadline.saturating_duration_since(Instant::now())) else {
            return Ok(Observation::Inconclusive {
                stage: Stage::LookupsDidNotEnter,
            });
        };
        let Some(slot) = entered.get_mut(index) else {
            return Ok(Observation::Inconclusive {
                stage: Stage::LookupsDidNotEnter,
            });
        };
        *slot = true;
    }
    if !entered.into_iter().all(|value| value) {
        return Ok(Observation::Inconclusive {
            stage: Stage::LookupsDidNotEnter,
        });
    }
    let Ok(mut last_cpu) = child.clock.read() else {
        return Ok(Observation::Inconclusive {
            stage: Stage::CpuSampleUnavailable,
        });
    };
    if child.stop.borrow().is_some() || last_cpu >= CPU_LIMIT {
        return Ok(Observation::Inconclusive {
            stage: Stage::ChildStoppedBeforeContention,
        });
    }
    loop {
        if let Some(reason) = *child.stop.borrow() {
            return Ok(Observation::CpuStopped { reason, last_cpu });
        }
        match child.clock.read() {
            Ok(cpu) => {
                ensure!(cpu >= last_cpu, "independent child CPU clock moved backwards");
                last_cpu = cpu;
                if cpu >= STARVATION_CPU && child.stop.borrow().is_none() {
                    return Ok(Observation::Starved { cpu });
                }
            }
            Err(_) => {
                if let Some(reason) = *child.stop.borrow() {
                    return Ok(Observation::CpuStopped { reason, last_cpu });
                }
                return Ok(Observation::Inconclusive {
                    stage: Stage::CpuSampleUnavailable,
                });
            }
        }
        if Instant::now() >= deadline {
            return Ok(Observation::Inconclusive {
                stage: Stage::NoCpuThresholdOrStop,
            });
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[derive(Clone, Copy, Debug)]
enum Operation {
    Lookup,
    Restore,
}

async fn contend(
    operation: Operation,
    store: Store,
    capture: Capture,
    receipt: NativeSnapshotReceipt,
    budget: CaptureBudget,
    entered: mpsc::Sender<usize>,
    index: usize,
) -> Result<Option<NativeSnapshotReceipt>> {
    match operation {
        Operation::Lookup => {
            entered.send(index)?;
            host_publication::existing(&store, &capture, &budget).await
        }
        Operation::Restore => {
            let directory = tempfile::Builder::new()
                .prefix("physical-restore-")
                .tempdir_in(store.directory.parent().context("fixture store parent absent")?)?;
            let lock = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(directory.path().join("owner.lock"))?;
            fs2::FileExt::lock_shared(&lock)?;
            let restore = host_restore::Restore::new(
                &store,
                &capture.tenant,
                &capture.worker,
                &receipt.reference,
                &capture.compatibility,
            );
            let stop = tokio_util::sync::CancellationToken::new();
            entered.send(index)?;
            let (directory, lock) = restore.prepare(Backend::Wasmtime, directory, lock, &stop).await?;
            let restored = std::fs::read(directory.path().join("restore.img"));
            directory.close()?;
            drop(lock);
            ensure!(
                restored? == b"synthetic immutable disk",
                "restore lost the retained disk"
            );
            Ok(Some(receipt))
        }
    }
}

async fn reclaim(child: &Arc<AsyncMutex<Child>>, supervisor: &mut tokio::task::JoinHandle<()>) -> Result<bool> {
    let production_finished = tokio::time::timeout(Duration::from_secs(5), &mut *supervisor)
        .await
        .is_ok_and(|result| result.is_ok());
    if !production_finished {
        supervisor.abort();
        let _ = supervisor.await;
    }
    let mut child = child.lock().await;
    if child.try_wait()?.is_none() {
        child.kill().await?;
    }
    child.wait().await?;
    ensure!(child.id().is_none(), "owned synthetic CPU child was not reaped");
    Ok(production_finished)
}

#[test]
fn cached_snapshot_lookup_does_not_starve_physical_cpu_supervision() -> Result<()> {
    physical_cpu_supervision(Operation::Lookup)
}

#[test]
fn snapshot_restore_does_not_starve_physical_cpu_supervision() -> Result<()> {
    physical_cpu_supervision(Operation::Restore)
}

fn physical_cpu_supervision(operation: Operation) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::new(directory.path())?;
    let disk = directory.path().join("immutable.img");
    std::fs::write(&disk, b"synthetic immutable disk")?;
    std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(0o400))?;
    let tenant = TenantId::new("lookup-tenant")?;
    let worker = WorkerId::new("lookup-worker")?;
    let captures = [
        Capture::new(
            &tenant,
            &worker,
            &LeaseId::new("lookup-one"),
            "capture",
            "synthetic".into(),
        )?,
        Capture::new(
            &tenant,
            &worker,
            &LeaseId::new("lookup-two"),
            "capture",
            "synthetic".into(),
        )?,
    ];
    let mut receipts = Vec::new();
    for capture in &captures {
        receipts.push(store.publish(capture.clone(), &disk, ColdDiskSnapshots::default())?);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let (ready, held) = mpsc::channel();
    let (monitor, monitored) = mpsc::channel();
    let (enter, entered) = mpsc::channel();
    let held_store = store.clone();
    let observer = std::thread::spawn(move || observe_while_gate_is_held(held_store, ready, monitored, entered));
    let gate_ready = held.recv_timeout(WATCHDOG);
    if let Err(error) = gate_ready {
        drop(monitor);
        drop(enter);
        let _ = observer.join();
        return Err(error.into());
    }
    let result = runtime.block_on(async {
        let child = Arc::new(AsyncMutex::new(
            Command::new("/bin/sh")
                .args(["-c", "while :; do :; done"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()?,
        ));
        let (outcome, stopped) = watch::channel(None);
        let supervised = crate::cpu_budget::supervise(Backend::Wasmtime, child.clone(), CPU_LIMIT, outcome).await;
        let mut supervisor = match supervised {
            Ok(Some(supervisor)) => supervisor,
            result => {
                let mut owned = child.lock().await;
                owned.kill().await?;
                owned.wait().await?;
                return Err(anyhow::anyhow!("synthetic CPU supervision setup failed: {result:?}"));
            }
        };
        let setup: Result<_> = (|| {
            let pid = child
                .try_lock()?
                .id()
                .context("synthetic CPU child exited during setup")?;
            let clock = oracle::Clock::open(pid)?;
            monitor.send(MonitoredChild {
                clock,
                stop: stopped.clone(),
            })?;
            Ok(())
        })();
        if let Err(error) = setup {
            supervisor.abort();
            let _ = supervisor.await;
            let mut owned = child.lock().await;
            owned.kill().await?;
            owned.wait().await?;
            return Err(error);
        }
        let mut watches = Vec::new();
        let mut lookups = Vec::new();
        for (index, (capture, receipt)) in captures.into_iter().zip(receipts).enumerate() {
            let (sender, receiver) = watch::channel(None);
            watches.push(sender);
            lookups.push(tokio::spawn(contend(
                operation,
                store.clone(),
                capture,
                receipt,
                CaptureBudget::new(Some(receiver)),
                enter.clone(),
                index,
            )));
        }
        drop(enter);
        let mut lookup_results = Vec::new();
        for lookup in lookups {
            lookup_results.push(lookup.await);
        }
        let production_finished = reclaim(&child, &mut supervisor).await?;
        drop(watches);
        let reason = *stopped.borrow();
        Ok::<_, anyhow::Error>((lookup_results, production_finished, reason))
    });
    drop(monitor);
    let observation = observer
        .join()
        .map_err(|_| anyhow::anyhow!("independent CPU observer panicked"))??;
    directory.close()?;
    let (lookups, production_finished, reason) = result?;
    ensure!(
        production_finished,
        "production CPU supervisor required fallback cleanup"
    );
    ensure!(
        reason == Some(CpuStop::Exhausted),
        "synthetic child did not end by typed CPU exhaustion"
    );
    for lookup in lookups {
        ensure!(lookup??.is_some(), "snapshot operation lost its retained receipt");
    }
    match observation {
        Observation::CpuStopped {
            reason: CpuStop::Exhausted,
            last_cpu,
        } => {
            ensure!(
                last_cpu < STARVATION_CPU,
                "CPU enforcement exceeded the independent limit"
            );
        }
        Observation::Starved { cpu } => {
            anyhow::bail!("{operation:?} starved physical CPU supervision: {cpu:?} exceeded {CPU_LIMIT:?}");
        }
        Observation::Inconclusive { stage } => {
            anyhow::bail!("inconclusive scheduler-starvation fixture: {stage:?}");
        }
        Observation::CpuStopped { reason, .. } => {
            anyhow::bail!("inconclusive synthetic CPU accounting outcome: {reason:?}");
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
mod oracle {
    use super::*;
    use std::mem::MaybeUninit;

    #[repr(C)]
    struct Ratio {
        numerator: u32,
        denominator: u32,
    }

    #[link(name = "System")]
    unsafe extern "C" {
        #[link_name = "mach_timebase_info"]
        fn mach_ratio(info: *mut Ratio) -> libc::c_int;
    }

    pub(super) struct Clock {
        pid: libc::pid_t,
        birth: u64,
        ratio: Ratio,
    }

    fn sample(pid: libc::pid_t) -> io::Result<libc::rusage_info_v0> {
        let mut usage = MaybeUninit::<libc::rusage_info_v0>::uninit();
        if unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V0, usage.as_mut_ptr().cast()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { usage.assume_init() })
    }

    impl Clock {
        pub(super) fn open(pid: u32) -> Result<Self> {
            let pid = libc::pid_t::try_from(pid)?;
            let birth = sample(pid)?.ri_proc_start_abstime;
            let mut ratio = Ratio {
                numerator: 0,
                denominator: 0,
            };
            ensure!(
                unsafe { mach_ratio(&mut ratio) } == 0 && ratio.numerator > 0 && ratio.denominator > 0,
                "independent Mach CPU ratio unavailable"
            );
            Ok(Self { pid, birth, ratio })
        }

        pub(super) fn read(&self) -> Result<Duration> {
            let usage = sample(self.pid)?;
            ensure!(
                usage.ri_proc_start_abstime == self.birth,
                "independent child birth changed"
            );
            let ticks = u128::from(usage.ri_user_time) + u128::from(usage.ri_system_time);
            let nanos = ticks * u128::from(self.ratio.numerator) / u128::from(self.ratio.denominator);
            Ok(Duration::from_nanos(u64::try_from(nanos)?))
        }
    }
}

#[cfg(target_os = "linux")]
mod oracle {
    use super::*;
    use std::os::unix::fs::FileExt as _;

    pub(super) struct Clock {
        stat: File,
        parent: u32,
        birth: u64,
        hz: u64,
    }

    impl Clock {
        pub(super) fn open(pid: u32) -> Result<Self> {
            let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })?;
            ensure!(hz > 0, "independent procfs CPU frequency unavailable");
            let mut clock = Self {
                stat: File::open(format!("/proc/{pid}/stat"))?,
                parent: std::process::id(),
                birth: 0,
                hz,
            };
            clock.birth = clock.fields()?.0;
            Ok(clock)
        }

        fn fields(&self) -> Result<(u64, u64)> {
            let mut bytes = [0; 4096];
            let count = self.stat.read_at(&mut bytes, 0)?;
            let end = bytes[..count]
                .iter()
                .rposition(|byte| *byte == b')')
                .context("independent procfs command absent")?;
            let fields: Vec<_> = std::str::from_utf8(&bytes[end + 1..count])?
                .split_ascii_whitespace()
                .collect();
            let value = |index: usize| -> Result<u64> {
                Ok(fields.get(index).context("independent procfs field absent")?.parse()?)
            };
            ensure!(value(1)? == u64::from(self.parent), "independent procfs parent changed");
            Ok((
                value(19)?,
                value(11)?
                    .checked_add(value(12)?)
                    .context("independent procfs CPU overflow")?,
            ))
        }

        pub(super) fn read(&self) -> Result<Duration> {
            let (birth, ticks) = self.fields()?;
            ensure!(birth == self.birth, "independent child birth changed");
            let nanos = u128::from(ticks % self.hz) * 1_000_000_000 / u128::from(self.hz);
            Ok(Duration::new(ticks / self.hz, u32::try_from(nanos)?))
        }
    }
}
