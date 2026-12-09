//! The host's budget, with no I/O: who holds what, who waits, and who goes next.
//!
//! CPU is split into lanes ([`Lane`]). Each lane keeps its own first-in, first-out
//! queue, so a full lane never holds up another: a waiting big build cannot delay a
//! small check. Memory is one budget for the whole host.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::lane::{self, Lane};

pub type LeaseId = u64;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Request {
    pub cpu: u32,
    pub mem_mb: u64,
    /// Work key ("issue-123", "pr-2049-tests"). Two live holders of one key are refused.
    pub key: Option<String>,
    pub cwd: PathBuf,
    /// The build's target dir when it is not the `target/` of the checkout in `cwd`.
    /// `gc` keeps it like the checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_dir: Option<PathBuf>,
    pub label: String,
    /// The size is a default, not a demand: cut the CPU to what the lane that takes
    /// the request holds, and the memory to the host budget, instead of refusing it.
    #[serde(default)]
    pub fit: bool,
}

impl Request {
    /// The directories whose owners this lease keeps from `gc`: where it runs and,
    /// when its build writes elsewhere, the directory holding that target dir. Compared
    /// by owner, as `gc` does for the target dirs it finds.
    pub fn work_dirs(&self) -> Vec<PathBuf> {
        std::iter::once(self.cwd.clone())
            .chain(
                self.target_dir
                    .as_ref()
                    .and_then(|t| Some(self.cwd.join(t).parent()?.to_owned())),
            )
            .collect()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Admit {
    Queued { id: LeaseId, position: usize },
    Refused(String),
}

/// What the OS says right now. `available_mb: None` skips the free-memory check.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostSignal {
    pub available_mb: Option<u64>,
    /// Memory pressure (PSI) is above the configured limit.
    pub pressured: bool,
}

/// A lane's load right now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneUse {
    /// Slots reserved, or tokens charged (one per lease).
    pub used: u32,
    pub running: u32,
}

/// Why a lane's head can or cannot start now.
enum Fit {
    Yes,
    /// Its lane has no room: other lanes are not its concern.
    NoCpu,
    /// It has its CPU and waits on memory, which every lane shares.
    NoMemory,
}

#[derive(Debug)]
struct Waiting {
    id: LeaseId,
    req: Request,
}

#[derive(Debug)]
pub struct Ledger {
    /// Highest `min_cpu` first, so the first lane that takes a request is its lane.
    lanes: Vec<Lane>,
    mem_total_mb: u64,
    reserve_mb: u64,
    next_id: LeaseId,
    leases: BTreeMap<LeaseId, Request>,
    queue: VecDeque<Waiting>,
}

impl Ledger {
    pub fn new(lanes: Vec<Lane>, mem_total_mb: u64, reserve_mb: u64) -> Result<Self, String> {
        Ok(Self {
            lanes: lane::validate(lanes)?,
            mem_total_mb,
            reserve_mb,
            next_id: 1,
            leases: BTreeMap::new(),
            queue: VecDeque::new(),
        })
    }

    pub fn lanes(&self) -> &[Lane] {
        &self.lanes
    }

    /// Index into [`Ledger::lanes`] of the lane that serves `req`.
    pub fn lane_of(&self, req: &Request) -> usize {
        let cpu = req.cpu.max(1);
        // `validate` guarantees the last lane takes 1 cpu, so the fallback is never used.
        self.lanes
            .iter()
            .position(|l| l.min_cpu <= cpu)
            .unwrap_or(self.lanes.len().saturating_sub(1))
    }

    pub fn lane_use(&self, lane: usize) -> LaneUse {
        self.leases
            .values()
            .filter(|r| r.cpu > 0 && self.lane_of(r) == lane)
            .fold(LaneUse::default(), |u, r| LaneUse {
                used: u.used + self.lanes[lane].cost(r.cpu),
                running: u.running + 1,
            })
    }

    pub fn mem_total_mb(&self) -> u64 {
        self.mem_total_mb
    }

    pub fn get(&self, id: LeaseId) -> Option<&Request> {
        self.leases.get(&id)
    }

    pub fn is_leased(&self, id: LeaseId) -> bool {
        self.leases.contains_key(&id)
    }

    pub fn leases(&self) -> impl Iterator<Item = (LeaseId, &Request)> {
        self.leases.iter().map(|(id, r)| (*id, r))
    }

    pub fn queued(&self) -> impl Iterator<Item = (LeaseId, &Request)> {
        self.queue.iter().map(|w| (w.id, &w.req))
    }

    pub fn mem_used_mb(&self) -> u64 {
        self.leases.values().map(|r| r.mem_mb).sum()
    }

    /// Queues `req`; the caller runs [`Ledger::pump`] to grant it, so there is one grant path.
    pub fn submit(&mut self, mut req: Request) -> Admit {
        req.cpu = req.cpu.max(1);
        if req.fit {
            self.fit_size(&mut req);
        }
        let lane = &self.lanes[self.lane_of(&req)];
        if lane.cost(req.cpu) > lane.size {
            return Admit::Refused(format!(
                "asks for {} cpu but lane {} has {} slots",
                req.cpu, lane.name, lane.size
            ));
        }
        if req.mem_mb > self.mem_total_mb {
            return Admit::Refused(format!(
                "asks for {} MB but the host budget is {} MB",
                req.mem_mb, self.mem_total_mb
            ));
        }
        if let Some(reason) = self.key_taken(&req) {
            return Admit::Refused(reason);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.queue.push_back(Waiting { id, req });
        Admit::Queued {
            id,
            position: self.queue.len(),
        }
    }

    /// Cuts `req`'s CPU to the lane that takes it and its memory to the host budget.
    fn fit_size(&self, req: &mut Request) {
        // Each pass lowers the CPU, so this ends at a lane the request fits.
        loop {
            let lane = &self.lanes[self.lane_of(req)];
            if lane.cost(req.cpu) <= lane.size {
                break;
            }
            req.cpu = lane.size;
        }
        req.mem_mb = req.mem_mb.min(self.mem_total_mb);
    }

    /// Why `req`'s work key cannot be used: another queued or running lease holds it.
    fn key_taken(&self, req: &Request) -> Option<String> {
        let key = req.key.as_ref()?;
        let (id, r) = self
            .leases()
            .chain(self.queued())
            .find(|(_, r)| r.key.as_ref() == Some(key))?;
        Some(format!(
            "key {key:?} is held by lease {id} ({}) in {}",
            r.label,
            r.cwd.display()
        ))
    }

    /// Leases `req` at once for work that already runs, such as a process that
    /// executes wasm in itself: it cannot wait in a queue, so the lease only accounts
    /// for it. The size is cut to its lane and the host budget, like a fitted request.
    /// With no CPU it holds memory only, and takes no lane's slots or tokens.
    pub fn hold(&mut self, mut req: Request) -> Result<LeaseId, String> {
        self.fit_size(&mut req);
        if let Some(reason) = self.key_taken(&req) {
            return Err(reason);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.leases.insert(id, req);
        Ok(id)
    }

    /// Drops a lease or a queued request and returns it. Unknown ids are ignored, so a
    /// double release is harmless.
    pub fn release(&mut self, id: LeaseId) -> Option<Request> {
        self.leases.remove(&id).or_else(|| {
            let at = self.queue.iter().position(|w| w.id == id)?;
            self.queue.remove(at).map(|w| w.req)
        })
    }

    /// Grants each lane's head while it fits. Nothing passes the head of its own lane,
    /// and once a head waits only on memory, nothing that queued after it takes memory:
    /// otherwise a stream of small leases could keep a big one waiting forever.
    pub fn pump(&mut self, host: HostSignal) -> Vec<LeaseId> {
        let mut granted = Vec::new();
        // Memory the OS reported free has not yet been touched by leases granted in this pass.
        let mut avail = host.available_mb;
        loop {
            let mut seen = vec![false; self.lanes.len()];
            let mut memory_held = false;
            let pick = (0..self.queue.len()).find(|&i| {
                let req = &self.queue[i].req;
                if std::mem::replace(&mut seen[self.lane_of(req)], true) {
                    return false;
                }
                match self.fit(req, avail, host.pressured) {
                    Fit::Yes => !memory_held || req.mem_mb == 0,
                    Fit::NoMemory => {
                        memory_held = true;
                        false
                    }
                    Fit::NoCpu => false,
                }
            });
            let Some(w) = pick.and_then(|at| self.queue.remove(at)) else {
                break;
            };
            avail = avail.map(|a| a.saturating_sub(w.req.mem_mb));
            self.leases.insert(w.id, w.req);
            granted.push(w.id);
        }
        granted
    }

    fn fit(&self, req: &Request, available_mb: Option<u64>, pressured: bool) -> Fit {
        let index = self.lane_of(req);
        let lane = &self.lanes[index];
        let now = self.lane_use(index);
        if now.used + lane.cost(req.cpu) > lane.size || lane.max_running.is_some_and(|m| now.running >= m) {
            return Fit::NoCpu;
        }
        let declared = self.mem_used_mb() + req.mem_mb <= self.mem_total_mb;
        // With nothing running, waiting on the OS can only wait forever, so admit anyway.
        let real = self.leases.is_empty()
            || (!pressured && available_mb.is_none_or(|a| a.saturating_sub(self.reserve_mb) >= req.mem_mb));
        if declared && real { Fit::Yes } else { Fit::NoMemory }
    }
}

#[cfg(test)]
mod tests;
