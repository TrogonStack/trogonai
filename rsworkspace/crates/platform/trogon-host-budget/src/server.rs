//! The daemon: one ledger per host, one connection per lease.

use std::collections::HashMap;
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, FileTypeExt as _, MetadataExt as _};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context as _;
use serde::Serialize;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::oneshot;

use crate::host::{self, MemorySource, PressureSource, ProcessTable};
use crate::jobserver::Pool;
use crate::lane::{Lane, LaneKind};
use crate::ledger::{Admit, HostSignal, LeaseId, Ledger, Request};
use crate::lifecycle::Isolation;
use crate::protocol::{self, ClientMsg, LaneView, LeaseView, ServerMsg, Status};

pub struct Config {
    pub socket: PathBuf,
    /// The CPU lanes; [`crate::constants::DEFAULT_LANES`] is the usual split.
    pub lanes: Vec<Lane>,
    pub mem_mb: u64,
    pub reserve_mb: u64,
    pub memory: MemorySource,
    pub pressure: PressureSource,
    /// Hold the queue while PSI memory `some avg10` is above this percentage.
    pub max_memory_pressure: f64,
    pub isolation: Isolation,
    /// Linux cgroup leases: set `memory.high` to the declared memory.
    pub memory_high: bool,
    pub log: Option<PathBuf>,
    pub tick: Duration,
    /// How long commands a previous daemon left running wait to be reclaimed
    /// ([`ClientMsg::Reclaim`]) before they are stopped. No work starts meanwhile.
    pub reclaim_grace: Duration,
}

#[derive(Default)]
struct Track {
    _checkout_locks: Vec<std::fs::File>,
    waiter: Option<oneshot::Sender<()>>,
    pid: Option<u32>,
    cgroup: Option<PathBuf>,
    queued_at: f64,
    granted_at: Option<f64>,
    peak_rss_mb: u64,
    /// Measured use: [`host::cgroup_used_mb`], else the process group's memory
    /// ([`ProcessTable`]).
    usage_mb: Option<u64>,
    /// Use the lease is credited with against its declaration ([`State::record_sample`]).
    credit_mb: u64,
    /// A [`ClientMsg::Hold`] lease: `pid` is the holder alone, not a process group.
    held: bool,
    retained: bool,
}

struct State {
    ledger: Ledger,
    track: HashMap<LeaseId, Track>,
    /// Last free-memory reading, refreshed by the ticker outside the lock.
    available_mb: Option<u64>,
    pressure: Option<f64>,
    max_pressure: f64,
    /// One jobserver per pool lane, indexed like [`Ledger::lanes`].
    pools: Vec<Option<Pool>>,
    isolation: Isolation,
    /// The start of each command scope's name ([`crate::lifecycle::scope_prefix`]).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    scope_prefix: String,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    memory_high: bool,
    /// Where cgroup commands' launchers record exit codes ([`crate::attachment::exec`]).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    exit_dir: Option<PathBuf>,
    /// Set after a restart while commands a previous daemon left running may still be
    /// reclaimed. Nothing new starts meanwhile.
    grace: Option<Grace>,
    log: Option<std::fs::File>,
}

/// The grace period after a restart ([`Config::reclaim_grace`]).
struct Grace {
    /// The cgroups, by scope unit, of leftover commands no client has reclaimed yet.
    leftovers: HashMap<String, PathBuf>,
    /// Woken when the last leftover is reclaimed, which ends the grace period early.
    all_reclaimed: Arc<tokio::sync::Notify>,
}

#[derive(Serialize)]
struct LogLine<'a> {
    lease: LeaseId,
    #[serde(flatten)]
    request: &'a Request,
    queued_at: f64,
    granted_at: Option<f64>,
    released_at: f64,
    peak_rss_mb: u64,
    clean: bool,
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

impl State {
    /// Free memory left once every running lease grows to its declaration: a lease
    /// holds `declared - measured use`, so a build that has not ramped up yet still
    /// counts, however many samples have passed since it started.
    fn remaining_mb(&self) -> Option<u64> {
        let held: u64 = self
            .ledger
            .leases()
            .map(|(id, r)| {
                let credit = self.track.get(&id).map_or(0, |t| t.credit_mb);
                r.mem_mb.saturating_sub(credit)
            })
            .sum();
        self.available_mb.map(|avail| avail.saturating_sub(held))
    }

    /// Takes one tick's readings: free memory and pressure, then each lease's use.
    /// A lease is credited with the lower of the use read before this free-memory
    /// reading (the last tick's, 0 before its first) and the one read after it, so
    /// memory a lease takes or frees between the reads never counts as both used and
    /// free. A running lease with no use reading this tick gets no credit.
    fn record_sample(&mut self, available_mb: Option<u64>, pressure: Option<f64>, usage: &HashMap<LeaseId, u64>) {
        self.available_mb = available_mb;
        self.pressure = pressure;
        for (id, tr) in self.track.iter_mut().filter(|(_, t)| t.granted_at.is_some()) {
            let after = usage.get(id).copied();
            tr.credit_mb = tr.usage_mb.zip(after).map_or(0, |(before, after)| before.min(after));
            tr.usage_mb = after;
            tr.peak_rss_mb = tr.peak_rss_mb.max(after.unwrap_or(0));
        }
    }

    fn signal(&self) -> HostSignal {
        HostSignal {
            available_mb: self.remaining_mb(),
            pressured: self.pressure.is_some_and(|p| p > self.max_pressure),
        }
    }

    fn pump(&mut self) {
        // Reclaimed commands go first: they already run.
        if self.grace.is_some() {
            return;
        }
        let t = now();
        let granted = self.ledger.pump(self.signal());
        for id in granted {
            if let Some(pool) = self.pool_of(id) {
                pool.lease_started();
            }
            if let Some(tr) = self.track.get_mut(&id) {
                tr.granted_at = Some(t);
                if let Some(w) = tr.waiter.take() {
                    let _ = w.send(());
                }
            }
        }
    }

    /// The lane lease `id` runs in, from its request as fitted. A memory-only lease
    /// (no CPU) runs in none.
    fn lane_of_lease(&self, id: LeaseId) -> Option<usize> {
        let req = self.ledger.get(id).filter(|r| r.cpu > 0)?;
        Some(self.ledger.lane_of(req))
    }

    /// The jobserver of the lane lease `id` runs in, when that lane is a pool.
    fn pool_of(&mut self, id: LeaseId) -> Option<&mut Pool> {
        let lane = self.lane_of_lease(id)?;
        self.pools.get_mut(lane)?.as_mut()
    }

    /// Leases `req` at once for process `pid`, which already runs ([`Ledger::hold`]).
    fn hold(&mut self, req: Request, pid: u32) -> Result<LeaseId, String> {
        self.start(
            req,
            Track {
                pid: Some(pid),
                held: true,
                ..Default::default()
            },
        )
    }

    /// Leases `req` at once for work that already runs, tracked as `track`.
    fn start(&mut self, req: Request, track: Track) -> Result<LeaseId, String> {
        let id = self.ledger.hold(req)?;
        if let Some(pool) = self.pool_of(id) {
            pool.lease_started();
        }
        let t = now();
        self.track.insert(
            id,
            Track {
                queued_at: t,
                granted_at: Some(t),
                ..track
            },
        );
        Ok(id)
    }

    /// Takes back the lease of the command a previous daemon started in scope `unit`.
    fn reclaim(&mut self, unit: &str, req: Request) -> Result<(LeaseId, PathBuf), String> {
        let grace = self.grace.as_mut();
        let cgroup = grace
            .and_then(|g| g.leftovers.remove(unit))
            .ok_or_else(|| format!("no command a previous daemon started runs in {unit}"))?;
        let track = Track {
            cgroup: Some(cgroup.clone()),
            ..Default::default()
        };
        let id = self.start(req, track)?;
        if let Some(grace) = self.grace.as_ref().filter(|g| g.leftovers.is_empty()) {
            grace.all_reclaimed.notify_one();
        }
        Ok((id, cgroup))
    }

    /// Return the reservation after cleanup or a canceled acquisition.
    fn release(&mut self, id: LeaseId, clean: bool) {
        if self.ledger.is_leased(id)
            && let Some(pool) = self.pool_of(id)
        {
            pool.lease_ended();
        }
        let request = self.ledger.release(id);
        if let Some(tr) = self.track.remove(&id)
            && let (Some(log), Some(request)) = (self.log.as_mut(), request.as_ref())
        {
            let line = LogLine {
                lease: id,
                request,
                queued_at: tr.queued_at,
                granted_at: tr.granted_at,
                released_at: now(),
                peak_rss_mb: tr.peak_rss_mb,
                clean,
            };
            // One append per line, so a reader never sees half of one.
            if let Ok(mut bytes) = serde_json::to_vec(&line) {
                bytes.push(b'\n');
                let _ = log.write_all(&bytes);
            }
        }
        self.pump();
    }

    fn status(&self) -> Status {
        let view = |(id, r): (LeaseId, &Request)| {
            let tr = self.track.get(&id);
            LeaseView {
                lease: id,
                request: r.clone(),
                pid: tr.and_then(|t| t.pid),
                rss_mb: tr.and_then(|t| t.usage_mb),
                cgroup: tr.and_then(|t| t.cgroup.clone()),
                retained: tr.is_some_and(|t| t.retained),
            }
        };
        let lanes = self
            .ledger
            .lanes()
            .iter()
            .enumerate()
            .map(|(i, lane)| LaneView {
                lane: lane.clone(),
                usage: self.ledger.lane_use(i),
                free_tokens: self.pools.get(i).and_then(Option::as_ref).and_then(Pool::free),
            })
            .collect();
        Status {
            lanes,
            mem_total_mb: self.ledger.mem_total_mb(),
            mem_used_mb: self.ledger.mem_used_mb(),
            available_mb: self.available_mb,
            memory_pressure_avg10: self.pressure,
            leases: self.ledger.leases().map(view).collect(),
            queued: self.ledger.queued().map(view).collect(),
        }
    }
}

type Shared = Arc<Mutex<State>>;

/// The daemon keeps serving after a client handler panics: the ledger is updated in
/// whole steps under the lock, so the state a panic leaves behind is still usable.
fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A granted lease while its command runs. Dropping it returns the budget, unless
/// cleanup could not be confirmed: then the lease stays reserved and is shown as
/// retained until `release --force`.
pub(crate) struct Lease {
    pub(crate) id: LeaseId,
    state: Shared,
    can_release: bool,
    clean: bool,
}

impl Lease {
    fn with_track<T>(&self, f: impl FnOnce(&mut Track) -> T) -> Option<T> {
        lock(&self.state).track.get_mut(&self.id).map(f)
    }
    pub(crate) fn started(&self, pid: u32) {
        self.with_track(|t| t.pid = Some(pid));
    }
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn in_cgroup(&self, cgroup: PathBuf) {
        self.with_track(|t| t.cgroup = Some(cgroup));
    }
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn record_peak(&self, mb: u64) {
        self.with_track(|t| t.peak_rss_mb = t.peak_rss_mb.max(mb));
    }
    fn request<T>(&self, f: impl FnOnce(&Request) -> T) -> Option<T> {
        let st = lock(&self.state);
        st.ledger.get(self.id).map(f)
    }
    /// What the grant tells the client: the CPU it may use and, when the lease runs in
    /// a pool lane, that pool's jobserver.
    fn grant_terms(&self) -> (u32, Option<String>) {
        let st = lock(&self.state);
        let cpu = st.ledger.get(self.id).map_or(1, |r| r.cpu);
        let jobserver = st
            .lane_of_lease(self.id)
            .and_then(|lane| st.pools.get(lane)?.as_ref())
            .map(Pool::makeflags);
        (cpu, jobserver)
    }
    pub(crate) fn isolation(&self) -> Isolation {
        lock(&self.state).isolation
    }
    /// The systemd unit this lease's command runs in under `cgroup` isolation.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn scope_unit(&self) -> String {
        format!("{}{}-{}", lock(&self.state).scope_prefix, std::process::id(), self.id)
    }
    /// Where the launcher of the command in scope `unit` records its exit code.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn exit_file(&self, unit: &str) -> Option<PathBuf> {
        Some(exit_file(lock(&self.state).exit_dir.as_ref()?, unit))
    }
    /// `memory.high` for this lease, when the daemon enforces declarations.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn memory_high_mb(&self) -> Option<u64> {
        let declared = self.request(|r| r.mem_mb)?;
        (lock(&self.state).memory_high && declared > 0).then_some(declared)
    }
    pub(crate) fn retain_on_failure(&mut self) {
        self.can_release = false;
    }
    pub(crate) fn confirm_absent(&mut self) {
        self.can_release = true;
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut st = lock(&self.state);
        if self.can_release {
            st.release(self.id, self.clean);
        } else if let Some(tr) = st.track.get_mut(&self.id) {
            tr.retained = true;
            tracing::warn!(
                lease = self.id,
                "retaining the lease after uncertain process cleanup; `host-budget release --force <lease>` frees it"
            );
        }
    }
}

/// `<socket><suffix>`: the daemon's files sit beside its socket.
fn beside(socket: &std::path::Path, suffix: &str) -> PathBuf {
    let mut path = socket.as_os_str().to_owned();
    path.push(suffix);
    PathBuf::from(path)
}

/// Where the launcher of the command in scope `unit` records its exit code.
fn exit_file(dir: &std::path::Path, unit: &str) -> PathBuf {
    dir.join(format!("{unit}.exit"))
}

/// An exclusive lock on `<socket>.lock`, released when the file closes.
fn lock_beside(socket: &std::path::Path) -> anyhow::Result<std::fs::File> {
    let path = beside(socket, ".lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)
        .with_context(|| format!("another daemon holds {}", path.display()))?;
    Ok(file)
}

pub async fn serve(cfg: Config) -> anyhow::Result<()> {
    // A bad lane set fails before the socket exists, so it leaves nothing behind.
    let ledger = Ledger::new(cfg.lanes, cfg.mem_mb, cfg.reserve_mb).map_err(anyhow::Error::msg)?;
    let pools = ledger
        .lanes()
        .iter()
        .map(|l| (l.kind == LaneKind::Pool).then(|| Pool::new(l.size)).transpose())
        .collect::<anyhow::Result<Vec<_>>>()?;
    // Held for the daemon's life, so a socket found here is a dead daemon's: two daemons
    // cannot both clear it and bind, leaving clients split across two ledgers.
    let _lock = lock_beside(&cfg.socket)?;
    if let Ok(meta) = std::fs::symlink_metadata(&cfg.socket) {
        anyhow::ensure!(
            meta.file_type().is_socket(),
            "{} exists and is not a socket",
            cfg.socket.display()
        );
        std::fs::remove_file(&cfg.socket)?;
    }
    let scope_prefix = crate::lifecycle::scope_prefix(&cfg.socket);
    let cgroup = cfg.isolation == Isolation::Cgroup;
    let exit_dir = cgroup.then(|| exit_dir(&cfg.socket)).transpose()?;
    // A dead daemon's commands may still run in their scopes, their clients waiting to
    // reclaim them: nothing new starts until they have, or the grace period ends.
    let leftovers = if cgroup {
        crate::lifecycle::leftover_scopes(&scope_prefix).await
    } else {
        HashMap::new()
    };
    let in_grace = !leftovers.is_empty();
    let listener = UnixListener::bind(&cfg.socket).with_context(|| format!("bind {}", cfg.socket.display()))?;
    let log = cfg
        .log
        .as_ref()
        .map(|p| std::fs::OpenOptions::new().create(true).append(true).open(p))
        .transpose()?;
    let lanes: Vec<String> = ledger.lanes().iter().map(ToString::to_string).collect();
    tracing::info!(
        lanes = lanes.join(" "),
        mem_mb = cfg.mem_mb,
        reserve_mb = cfg.reserve_mb,
        isolation = ?cfg.isolation,
        socket = %cfg.socket.display(),
        "serving"
    );
    let state: Shared = Arc::new(Mutex::new(State {
        ledger,
        track: HashMap::new(),
        available_mb: cfg.memory.available_mb(),
        pressure: cfg.pressure.memory_some_avg10(),
        max_pressure: cfg.max_memory_pressure,
        pools,
        isolation: cfg.isolation,
        scope_prefix,
        memory_high: cfg.memory_high,
        exit_dir,
        grace: in_grace.then(|| Grace {
            leftovers,
            all_reclaimed: Arc::default(),
        }),
        log,
    }));
    if in_grace {
        tokio::spawn(end_grace(state.clone(), cfg.reclaim_grace));
    }
    tokio::spawn(tick(state.clone(), cfg.memory, cfg.pressure, cfg.tick));

    loop {
        let (stream, _) = listener.accept().await?;
        let st = state.clone();
        tokio::spawn(async move {
            if let Err(e) = handle(stream, st).await {
                tracing::warn!(error = format!("{e:#}"), "connection ended with an error");
            }
        });
    }
}

/// `<socket>.exits`, private to this user.
fn exit_dir(socket: &std::path::Path) -> anyhow::Result<PathBuf> {
    let path = beside(socket, ".exits");
    match std::fs::DirBuilder::new().mode(0o700).create(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(e).with_context(|| format!("create {}", path.display()));
        }
        _ => {}
    }
    // Another user's directory, or a link to one, could feed this daemon exit codes.
    let meta = std::fs::symlink_metadata(&path)?;
    anyhow::ensure!(
        meta.is_dir() && meta.uid() == rustix::process::getuid().as_raw() && meta.mode() & 0o077 == 0,
        "{} is not a directory private to this user",
        path.display()
    );
    Ok(path)
}

/// Ends the grace period once every leftover command is reclaimed or `grace` passes:
/// stops the commands nobody reclaimed, then lets queued work start.
async fn end_grace(state: Shared, grace: Duration) {
    let Some(all_reclaimed) = lock(&state).grace.as_ref().map(|g| g.all_reclaimed.clone()) else {
        return;
    };
    tokio::select! {
        () = tokio::time::sleep(grace) => {}
        () = all_reclaimed.notified() => {}
    }
    // The grace period lasts until they are stopped, so nothing starts beside them, and
    // a reclaim that comes now finds nothing to take.
    let unclaimed = lock(&state)
        .grace
        .as_mut()
        .map(|g| std::mem::take(&mut g.leftovers))
        .unwrap_or_default();
    #[cfg(target_os = "linux")]
    {
        let cgroups: Vec<PathBuf> = unclaimed.values().cloned().collect();
        crate::lifecycle::stop_scopes(&cgroups).await;
    }
    let mut st = lock(&state);
    if let Some(dir) = &st.exit_dir {
        for unit in unclaimed.keys() {
            let _ = std::fs::remove_file(exit_file(dir, unit));
        }
    }
    st.grace = None;
    st.pump();
}

/// Samples memory, pressure and lease use off the lock, then re-checks the queue: free
/// memory changes without any lease event.
async fn tick(state: Shared, memory: MemorySource, pressure: PressureSource, every: Duration) {
    let mut interval = tokio::time::interval(every);
    loop {
        interval.tick().await;
        let leases: Vec<(LeaseId, Option<u32>, Option<PathBuf>, bool)> = lock(&state)
            .track
            .iter()
            .filter(|(_, t)| t.granted_at.is_some())
            .map(|(id, t)| (*id, t.pid, t.cgroup.clone(), t.held))
            .collect();
        let (memory, pressure) = (memory.clone(), pressure.clone());
        let Ok((avail, psi, usage)) = tokio::task::spawn_blocking(move || {
            // Free memory first: [`State::record_sample`] brackets it with use readings.
            let (avail, psi) = (memory.available_mb(), pressure.memory_some_avg10());
            // A held lease is one known process, read on its own: no host-wide listing.
            let groups: Vec<u32> = leases
                .iter()
                .filter(|(_, _, cg, held)| cg.is_none() && !held)
                .filter_map(|(_, pid, _, _)| *pid)
                .collect();
            let table = (!groups.is_empty()).then(|| ProcessTable::snapshot(&groups));
            let usage: HashMap<LeaseId, u64> = leases
                .iter()
                .filter_map(|(id, pid, cg, held)| {
                    let mb = match (cg, held) {
                        (Some(cg), _) => host::cgroup_used_mb(cg)?,
                        (None, false) => table.as_ref()?.group_mb((*pid)?),
                        (None, true) => host::process_mb((*pid)?),
                    };
                    Some((*id, mb))
                })
                .collect();
            (avail, psi, usage)
        })
        .await
        else {
            continue;
        };
        let mut st = lock(&state);
        st.record_sample(avail, psi, &usage);
        let State { ledger, pools, .. } = &mut *st;
        for (i, pool) in pools.iter_mut().enumerate() {
            let Some(pool) = pool else { continue };
            if ledger.lane_use(i).running == 0 {
                // Tokens held by a build that was killed never come back on their own.
                pool.refill();
            }
            pool.collect();
        }
        st.pump();
    }
}

async fn handle(stream: UnixStream, state: Shared) -> anyhow::Result<()> {
    let peer = stream.peer_cred()?;
    anyhow::ensure!(
        peer.uid() == rustix::process::getuid().as_raw(),
        "unexpected client owner"
    );
    let (mut lines, mut w) = protocol::split(stream);
    let req = match protocol::recv::<ClientMsg>(&mut lines).await? {
        None => return Ok(()),
        Some(ClientMsg::Status) => {
            let status = lock(&state).status();
            return protocol::send(&mut w, &ServerMsg::Status(status)).await;
        }
        Some(ClientMsg::ForceRelease { lease }) => {
            let reply = {
                let mut st = lock(&state);
                if st.track.get(&lease).is_some_and(|t| t.retained) {
                    st.release(lease, false);
                    ServerMsg::Released
                } else {
                    ServerMsg::Refused {
                        reason: format!("lease {lease} is not retained"),
                    }
                }
            };
            return protocol::send(&mut w, &reply).await;
        }
        Some(ClientMsg::Hold(req)) => return hold(req, peer.pid(), lines, w, state).await,
        Some(ClientMsg::Reclaim { scope, request }) => return reclaim(scope, request, lines, w, state).await,
        Some(ClientMsg::Acquire(req)) => req,
        Some(other) => anyhow::bail!("expected acquire, status or release, got {other:?}"),
    };

    let work_dirs = req.work_dirs();
    let locks = tokio::task::spawn_blocking(move || crate::gc::build_locks(&work_dirs)).await??;
    let (tx, rx) = oneshot::channel();
    let admitted = {
        let mut st = lock(&state);
        match st.ledger.submit(req) {
            Admit::Refused(reason) => Err(reason),
            Admit::Queued { id, position } => {
                st.track.insert(
                    id,
                    Track {
                        queued_at: now(),
                        waiter: Some(tx),
                        _checkout_locks: locks,
                        ..Default::default()
                    },
                );
                st.pump();
                Ok((id, position, st.ledger.is_leased(id)))
            }
        }
    };
    let (id, position, granted_now) = match admitted {
        Ok(admitted) => admitted,
        Err(reason) => return protocol::send(&mut w, &ServerMsg::Refused { reason }).await,
    };
    let mut lease = Lease {
        id,
        state,
        can_release: true,
        clean: false,
    };
    if !granted_now {
        protocol::send(&mut w, &ServerMsg::Queued { lease: id, position }).await?;
        tokio::select! {
            result = rx => result?,
            _ = lines.next_line() => return Ok(()),
        }
    }
    let (cpu, jobserver) = lease.grant_terms();
    let scope = (lease.isolation() == Isolation::Cgroup).then(|| lease.scope_unit());
    protocol::send(
        &mut w,
        &ServerMsg::Granted {
            lease: id,
            cpu,
            jobserver,
            scope,
        },
    )
    .await?;
    let endpoint = match protocol::recv(&mut lines).await? {
        Some(ClientMsg::Launch { endpoint }) => endpoint,
        None => return Ok(()),
        other => anyhow::bail!("expected launch, got {other:?}"),
    };
    let result = crate::lifecycle::run(&mut lease, &endpoint, &mut lines).await;
    report(lease, result, &mut lines, w).await
}

/// Gives the lease back and tells a client still there how its command ended.
async fn report(
    mut lease: Lease,
    result: anyhow::Result<(i32, bool)>,
    lines: &mut protocol::Reader,
    mut w: tokio::net::unix::OwnedWriteHalf,
) -> anyhow::Result<()> {
    let (code, connected) = match result {
        Ok(result) => result,
        Err(error) => {
            drop(lease);
            return protocol::send(
                &mut w,
                &ServerMsg::Failed {
                    reason: format!("{error:#}"),
                },
            )
            .await;
        }
    };
    // The lease ended cleanly only if the client takes the code. One killed before its
    // command attached can still look connected: its launcher fails at once, and the
    // command may end before the daemon reads the client's EOF.
    if connected && protocol::send(&mut w, &ServerMsg::Exited { code }).await.is_ok() {
        let collected = async {
            loop {
                match protocol::recv(lines).await {
                    Ok(Some(ClientMsg::Collected)) => break true,
                    // A signal sent while the command ended.
                    Ok(Some(ClientMsg::Signal { .. })) => continue,
                    _ => break false,
                }
            }
        };
        lease.clean = tokio::time::timeout(crate::constants::COLLECT_TIMEOUT, collected)
            .await
            .unwrap_or(false);
    }
    // Logged before the connection closes, which is when the client exits.
    drop(lease);
    Ok(())
}

/// Serves a [`ClientMsg::Reclaim`]: the client of a command a previous daemon started
/// takes its lease back, and learns how the command ends as if nothing had happened.
async fn reclaim(
    scope: String,
    req: Request,
    mut lines: protocol::Reader,
    mut w: tokio::net::unix::OwnedWriteHalf,
    state: Shared,
) -> anyhow::Result<()> {
    let claimed = lock(&state).reclaim(&scope, req);
    let (id, cgroup) = match claimed {
        Ok(claimed) => claimed,
        Err(reason) => return protocol::send(&mut w, &ServerMsg::Refused { reason }).await,
    };
    let mut lease = Lease {
        id,
        state,
        can_release: true,
        clean: false,
    };
    let (cpu, jobserver) = lease.grant_terms();
    let exit_file = lease.exit_file(&scope);
    protocol::send(
        &mut w,
        &ServerMsg::Granted {
            lease: id,
            cpu,
            jobserver,
            // Kept, so the client can reclaim it again after another restart.
            scope: Some(scope),
        },
    )
    .await?;
    let result = match exit_file {
        Some(exit_file) => crate::lifecycle::adopt(&mut lease, &cgroup, &exit_file, &mut lines).await,
        None => Err(anyhow::anyhow!("no directory for exit codes")),
    };
    report(lease, result, &mut lines, w).await
}

/// Serves a [`ClientMsg::Hold`]: the connecting process `pid` holds the lease until it
/// closes the connection, by exiting or by letting go.
async fn hold(
    req: Request,
    pid: Option<i32>,
    mut lines: protocol::Reader,
    mut w: tokio::net::unix::OwnedWriteHalf,
    state: Shared,
) -> anyhow::Result<()> {
    let pid = pid
        .and_then(|p| u32::try_from(p).ok())
        .context("the kernel did not report the holder's pid")?;
    let held = lock(&state).hold(req, pid);
    let id = match held {
        Ok(id) => id,
        Err(reason) => return protocol::send(&mut w, &ServerMsg::Refused { reason }).await,
    };
    // Nothing was launched, so nothing is left to clean up when the holder lets go.
    let lease = Lease {
        id,
        state,
        can_release: true,
        clean: true,
    };
    let (cpu, jobserver) = lease.grant_terms();
    protocol::send(
        &mut w,
        &ServerMsg::Granted {
            lease: id,
            cpu,
            jobserver,
            scope: None,
        },
    )
    .await?;
    while lines.next_line().await?.is_some() {}
    drop(lease);
    Ok(())
}

#[cfg(test)]
mod tests;
