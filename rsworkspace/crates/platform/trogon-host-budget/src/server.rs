//! The daemon: one ledger per host, one connection per lease.

use std::collections::HashMap;
use std::io::Write as _;
use std::os::unix::fs::FileTypeExt as _;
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
    /// The CPU lanes; [`crate::lane::DEFAULT_LANES`] is the usual split.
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
    /// Measured use: cgroup `memory.current`, else the process group's RSS.
    usage_mb: Option<u64>,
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
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    memory_high: bool,
    log: Option<std::fs::File>,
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
                let used = self.track.get(&id).and_then(|t| t.usage_mb).unwrap_or(0);
                r.mem_mb.saturating_sub(used)
            })
            .sum();
        self.available_mb.map(|avail| avail.saturating_sub(held))
    }

    fn signal(&self) -> HostSignal {
        HostSignal {
            available_mb: self.remaining_mb(),
            pressured: self.pressure.is_some_and(|p| p > self.max_pressure),
        }
    }

    fn pump(&mut self) {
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

    /// The jobserver of the lane lease `id` runs in, when that lane is a pool.
    fn pool_of(&mut self, id: LeaseId) -> Option<&mut Pool> {
        let lane = self.ledger.lane_of(self.ledger.get(id)?);
        self.pools.get_mut(lane)?.as_mut()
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
            let _ = serde_json::to_writer(&mut *log, &line).and_then(|_| writeln!(log).map_err(serde_json::Error::io));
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
    pub(crate) fn isolation(&self) -> Isolation {
        lock(&self.state).isolation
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
            eprintln!(
                "host-budget: retaining lease {} after uncertain process cleanup; `host-budget release --force {}` frees it",
                self.id, self.id
            );
        }
    }
}

/// An exclusive lock on `<socket>.lock`, released when the file closes.
fn lock_beside(socket: &std::path::Path) -> anyhow::Result<std::fs::File> {
    let mut path = socket.as_os_str().to_owned();
    path.push(".lock");
    let path = PathBuf::from(path);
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
    let listener = UnixListener::bind(&cfg.socket).with_context(|| format!("bind {}", cfg.socket.display()))?;
    let log = cfg
        .log
        .as_ref()
        .map(|p| std::fs::OpenOptions::new().create(true).append(true).open(p))
        .transpose()?;
    let lanes: Vec<String> = ledger.lanes().iter().map(ToString::to_string).collect();
    eprintln!(
        "host-budget: lanes {}, {} MB, reserve {} MB, {:?} isolation, on {}",
        lanes.join(" "),
        cfg.mem_mb,
        cfg.reserve_mb,
        cfg.isolation,
        cfg.socket.display()
    );
    let state: Shared = Arc::new(Mutex::new(State {
        ledger,
        track: HashMap::new(),
        available_mb: cfg.memory.available_mb(),
        pressure: cfg.pressure.memory_some_avg10(),
        max_pressure: cfg.max_memory_pressure,
        pools,
        isolation: cfg.isolation,
        memory_high: cfg.memory_high,
        log,
    }));
    tokio::spawn(tick(state.clone(), cfg.memory, cfg.pressure, cfg.tick));

    loop {
        let (stream, _) = listener.accept().await?;
        let st = state.clone();
        tokio::spawn(async move {
            if let Err(e) = handle(stream, st).await {
                eprintln!("host-budget: connection: {e:#}");
            }
        });
    }
}

/// Samples memory, pressure and lease use off the lock, then re-checks the queue: free
/// memory changes without any lease event.
async fn tick(state: Shared, memory: MemorySource, pressure: PressureSource, every: Duration) {
    let mut interval = tokio::time::interval(every);
    loop {
        interval.tick().await;
        let leases: Vec<(LeaseId, Option<u32>, Option<PathBuf>)> = lock(&state)
            .track
            .iter()
            .filter(|(_, t)| t.granted_at.is_some())
            .map(|(id, t)| (*id, t.pid, t.cgroup.clone()))
            .collect();
        let (memory, pressure) = (memory.clone(), pressure.clone());
        let Ok((avail, psi, usage)) = tokio::task::spawn_blocking(move || {
            let needs_ps = leases.iter().any(|(_, pid, cg)| pid.is_some() && cg.is_none());
            let table = needs_ps.then(ProcessTable::snapshot);
            let usage: Vec<(LeaseId, u64)> = leases
                .iter()
                .filter_map(|(id, pid, cg)| {
                    let mb = match cg {
                        Some(cg) => host::cgroup_mb(cg, "memory.current")?,
                        None => table.as_ref()?.group_rss_mb((*pid)?),
                    };
                    Some((*id, mb))
                })
                .collect();
            (memory.available_mb(), pressure.memory_some_avg10(), usage)
        })
        .await
        else {
            continue;
        };
        let mut st = lock(&state);
        st.available_mb = avail;
        st.pressure = psi;
        for (id, mb) in usage {
            if let Some(tr) = st.track.get_mut(&id) {
                tr.usage_mb = Some(mb);
                tr.peak_rss_mb = tr.peak_rss_mb.max(mb);
            }
        }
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
    anyhow::ensure!(
        stream.peer_cred()?.uid() == rustix::process::getuid().as_raw(),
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
        Some(ClientMsg::Acquire(req)) => req,
        Some(other) => anyhow::bail!("expected acquire, status or release, got {other:?}"),
    };

    let cwd = req.cwd.clone();
    let locks = tokio::task::spawn_blocking(move || crate::gc::build_locks(&cwd)).await??;
    let (tx, rx) = oneshot::channel();
    let admitted = {
        let mut st = lock(&state);
        let lane = st.ledger.lane_of(&req);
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
                let jobserver = st.pools.get(lane).and_then(Option::as_ref).map(Pool::makeflags);
                Ok((id, position, st.ledger.is_leased(id), jobserver))
            }
        }
    };
    let (id, position, granted_now, jobserver) = match admitted {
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
    let cpu = lease.request(|r| r.cpu).unwrap_or(1);
    protocol::send(
        &mut w,
        &ServerMsg::Granted {
            lease: id,
            cpu,
            jobserver,
        },
    )
    .await?;
    let endpoint = match protocol::recv(&mut lines).await? {
        Some(ClientMsg::Launch { endpoint }) => endpoint,
        None => return Ok(()),
        other => anyhow::bail!("expected launch, got {other:?}"),
    };
    let (code, connected) = match crate::lifecycle::run(&mut lease, &endpoint, &mut lines).await {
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
    lease.clean = connected;
    drop(lease);
    if connected {
        protocol::send(&mut w, &ServerMsg::Exited { code }).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    fn state(cpu: u32) -> Shared {
        Arc::new(Mutex::new(State {
            ledger: Ledger::new(vec![crate::lane::lane(&format!("slots=slots:{cpu}"))], 32_000, 0).unwrap(),
            track: HashMap::new(),
            available_mb: Some(5_000),
            pressure: None,
            max_pressure: 10.0,
            pools: vec![None],
            isolation: Isolation::default(),
            memory_high: false,
            log: None,
        }))
    }

    async fn request(socket: &mut UnixStream, key: &str, mem_mb: u64) {
        protocol::send(
            socket,
            &ClientMsg::Acquire(Request {
                cpu: 1,
                mem_mb,
                key: Some(key.into()),
                cwd: std::env::current_dir().unwrap(),
                label: key.into(),
                fit: false,
            }),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn failed_queue_reply_returns_the_work_key() {
        let state = state(1);
        let (mut holder, server) = UnixStream::pair().unwrap();
        request(&mut holder, "holder", 0).await;
        let running = tokio::spawn(handle(server, state.clone()));
        let (mut holder_read, holder_write) = protocol::split(holder);
        let reply: ServerMsg = protocol::recv(&mut holder_read).await.unwrap().unwrap();
        assert!(matches!(reply, ServerMsg::Granted { .. }));

        let (mut gone, mut server) = UnixStream::pair().unwrap();
        request(&mut gone, "canceled", 0).await;
        // Keep the request readable and deterministically fail the daemon's reply.
        server.shutdown().await.unwrap();
        let error = handle(server, state.clone()).await.unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().map(std::io::Error::kind),
            Some(std::io::ErrorKind::BrokenPipe)
        );
        assert_eq!(
            lock(&state).ledger.queued().count(),
            0,
            "abandoned request kept its key"
        );
        drop((holder_read, holder_write));
        running.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn arrivals_share_the_same_memory_sample() {
        let state = state(4);
        let mut clients = Vec::new();
        for key in ["first", "second"] {
            let (mut client, server) = UnixStream::pair().unwrap();
            request(&mut client, key, 3000).await;
            let task = tokio::spawn(handle(server, state.clone()));
            let (mut read, write) = protocol::split(client);
            let reply: ServerMsg = protocol::recv(&mut read).await.unwrap().unwrap();
            if key == "first" {
                assert!(matches!(reply, ServerMsg::Granted { .. }));
            } else {
                assert!(
                    matches!(reply, ServerMsg::Queued { .. }),
                    "both arrivals spent the same 5000 MB"
                );
            }
            clients.push((read, write, task));
        }
    }

    #[test]
    fn a_lease_holds_its_declared_memory_until_it_uses_it() {
        let state = state(4);
        let mut st = lock(&state);
        let Admit::Queued { id, .. } = st.ledger.submit(Request {
            cpu: 1,
            mem_mb: 3000,
            key: None,
            cwd: "/w".into(),
            label: "build".into(),
            fit: false,
        }) else {
            panic!()
        };
        st.track.insert(id, Track::default());
        st.pump();
        assert_eq!(st.remaining_mb(), Some(2000));
        // Several samples later the build has used 1 GB of its 3: 2 GB is still held.
        st.track.get_mut(&id).unwrap().usage_mb = Some(1000);
        st.available_mb = Some(4000);
        assert_eq!(st.remaining_mb(), Some(2000));
        // Using more than it declared holds nothing extra; the OS reading already shows it.
        st.track.get_mut(&id).unwrap().usage_mb = Some(3500);
        st.available_mb = Some(1500);
        assert_eq!(st.remaining_mb(), Some(1500));
    }

    #[tokio::test]
    async fn only_a_retained_lease_can_be_force_released() {
        let state = state(1);
        {
            let mut st = lock(&state);
            let Admit::Queued { id, .. } = st.ledger.submit(Request {
                cpu: 1,
                mem_mb: 0,
                key: None,
                cwd: "/w".into(),
                label: "stuck".into(),
                fit: false,
            }) else {
                panic!()
            };
            st.track.insert(id, Track::default());
            st.pump();
        }
        let mut lease = Lease {
            id: 1,
            state: state.clone(),
            can_release: true,
            clean: false,
        };
        lease.retain_on_failure();
        drop(lease);
        assert_eq!(lock(&state).ledger.lane_use(0).used, 1, "retained lease kept its cpu");

        let ask = |lease| {
            let state = state.clone();
            async move {
                let (mut client, server) = UnixStream::pair().unwrap();
                protocol::send(&mut client, &ClientMsg::ForceRelease { lease })
                    .await
                    .unwrap();
                handle(server, state).await.unwrap();
                let (mut read, _w) = protocol::split(client);
                protocol::recv::<ServerMsg>(&mut read).await.unwrap().unwrap()
            }
        };
        assert!(matches!(ask(7).await, ServerMsg::Refused { .. }));
        assert!(matches!(ask(1).await, ServerMsg::Released));
        assert_eq!(lock(&state).ledger.lane_use(0).used, 0);
    }
}
