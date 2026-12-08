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
    pub label: String,
    /// The size is a default, not a demand: cut the CPU to what the lane that takes
    /// the request holds, and the memory to the host budget, instead of refusing it.
    #[serde(default)]
    pub fit: bool,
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
            .filter(|r| self.lane_of(r) == lane)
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
        // Each pass lowers the CPU, so this ends at a lane the request fits.
        while req.fit {
            let lane = &self.lanes[self.lane_of(&req)];
            if lane.cost(req.cpu) <= lane.size {
                break;
            }
            req.cpu = lane.size;
        }
        if req.fit {
            req.mem_mb = req.mem_mb.min(self.mem_total_mb);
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
        if let Some(key) = &req.key {
            let holder = self
                .leases()
                .chain(self.queued())
                .find(|(_, r)| r.key.as_ref() == Some(key));
            if let Some((id, r)) = holder {
                return Admit::Refused(format!(
                    "key {key:?} is held by lease {id} ({}) in {}",
                    r.label,
                    r.cwd.display()
                ));
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        self.queue.push_back(Waiting { id, req });
        Admit::Queued {
            id,
            position: self.queue.len(),
        }
    }

    /// Drops a lease or a queued request and returns it. Unknown ids are ignored, so a
    /// double release is harmless.
    pub fn release(&mut self, id: LeaseId) -> Option<Request> {
        self.leases.remove(&id).or_else(|| {
            let at = self.queue.iter().position(|w| w.id == id)?;
            self.queue.remove(at).map(|w| w.req)
        })
    }

    /// Grants each lane's head while it fits. Nothing passes the head of its own lane.
    pub fn pump(&mut self, host: HostSignal) -> Vec<LeaseId> {
        let mut granted = Vec::new();
        // Memory the OS reported free has not yet been touched by leases granted in this pass.
        let mut avail = host.available_mb;
        loop {
            let mut seen = vec![false; self.lanes.len()];
            let pick = (0..self.queue.len()).find(|&i| {
                let lane = self.lane_of(&self.queue[i].req);
                !std::mem::replace(&mut seen[lane], true) && self.fits(&self.queue[i].req, avail, host.pressured)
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

    fn fits(&self, req: &Request, available_mb: Option<u64>, pressured: bool) -> bool {
        let index = self.lane_of(req);
        let lane = &self.lanes[index];
        let now = self.lane_use(index);
        let cpu_ok = now.used + lane.cost(req.cpu) <= lane.size && lane.max_running.is_none_or(|m| now.running < m);
        let declared = cpu_ok && self.mem_used_mb() + req.mem_mb <= self.mem_total_mb;
        // With nothing running, waiting on the OS can only wait forever, so admit anyway.
        let real = self.leases.is_empty()
            || (!pressured && available_mb.is_none_or(|a| a.saturating_sub(self.reserve_mb) >= req.mem_mb));
        declared && real
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lane::{LaneKind, lane};

    fn req(cpu: u32, mem_mb: u64) -> Request {
        Request {
            cpu,
            mem_mb,
            key: None,
            cwd: "/w".into(),
            label: "t".into(),
            fit: false,
        }
    }

    fn keyed(key: &str) -> Request {
        Request {
            key: Some(key.into()),
            ..req(1, 0)
        }
    }

    fn slots(cpu: u32, mem_mb: u64, reserve_mb: u64) -> Ledger {
        Ledger::new(vec![lane(&format!("slots=slots:{cpu}"))], mem_mb, reserve_mb).unwrap()
    }

    fn free(mb: u64) -> HostSignal {
        HostSignal {
            available_mb: Some(mb),
            pressured: false,
        }
    }

    const ANY: HostSignal = HostSignal {
        available_mb: None,
        pressured: false,
    };

    /// Submit and pump, the way the daemon does; returns whether `req` started.
    fn admit(l: &mut Ledger, r: Request, host: HostSignal) -> bool {
        let Admit::Queued { id, .. } = l.submit(r) else {
            panic!("refused")
        };
        l.pump(host);
        l.is_leased(id)
    }

    #[test]
    fn grants_until_cpu_is_spent_then_queues() {
        let mut l = slots(4, 1000, 0);
        assert!(admit(&mut l, req(2, 0), ANY));
        assert!(admit(&mut l, req(2, 0), ANY));
        assert!(!admit(&mut l, req(2, 0), ANY));
        l.release(1);
        assert_eq!(l.pump(ANY), vec![3]);
    }

    #[test]
    fn declared_memory_is_a_budget_too() {
        let mut l = slots(16, 1000, 0);
        assert!(admit(&mut l, req(1, 800), ANY));
        assert!(!admit(&mut l, req(1, 300), ANY));
    }

    #[test]
    fn strict_fifo_within_a_lane() {
        let mut l = slots(4, 1000, 0);
        admit(&mut l, req(3, 0), ANY);
        assert!(!admit(&mut l, req(4, 0), ANY));
        // Fits right now, but the 4-cpu request is ahead of it.
        assert!(!admit(&mut l, req(1, 0), ANY));
        l.release(1);
        assert_eq!(l.pump(ANY), vec![2]);
        l.release(2);
        assert_eq!(l.pump(ANY), vec![3]);
    }

    #[test]
    fn real_memory_pressure_holds_the_queue() {
        let mut l = slots(16, 100_000, 1000);
        assert!(admit(&mut l, req(1, 2000), free(10_000)));
        // The OS says 2.5 GB free, 1 GB is reserve: a 2 GB job waits.
        assert!(!admit(&mut l, req(1, 2000), free(2500)));
        assert!(l.pump(free(2500)).is_empty());
        assert_eq!(l.pump(free(3000)), vec![2]);
    }

    #[test]
    fn psi_pressure_holds_the_queue_but_not_an_idle_host() {
        let pressured = HostSignal {
            available_mb: Some(100_000),
            pressured: true,
        };
        let mut l = slots(16, 100_000, 0);
        assert!(admit(&mut l, req(1, 0), pressured), "idle host must make progress");
        assert!(!admit(&mut l, req(1, 0), pressured));
        assert_eq!(l.pump(free(100_000)), vec![2]);
    }

    #[test]
    fn one_pump_does_not_spend_the_same_free_memory_twice() {
        let mut l = slots(24, 100_000, 0);
        admit(&mut l, req(8, 0), ANY);
        admit(&mut l, req(16, 0), ANY);
        assert!(!admit(&mut l, req(8, 3000), ANY));
        assert!(!admit(&mut l, req(8, 3000), ANY));
        l.release(2);
        // 5 GB free covers one 3 GB job, not two.
        assert_eq!(l.pump(free(5000)), vec![3]);
    }

    #[test]
    fn a_pool_lane_charges_one_token_per_lease() {
        let mut l = Ledger::new(vec![lane("all=pool:4")], 10_000, 0).unwrap();
        for _ in 0..4 {
            assert!(admit(&mut l, req(8, 1000), ANY), "cpu is the pool's to share");
        }
        assert!(!admit(&mut l, req(1, 0), ANY), "more leases than tokens");
    }

    #[test]
    fn small_work_starts_beside_big_builds_holding_every_slot() {
        let mut l = Ledger::new(vec![lane("big=slots:16,min-cpu=4"), lane("small=pool:2")], 100_000, 0).unwrap();
        assert!(admit(&mut l, req(8, 1000), ANY));
        assert!(admit(&mut l, req(8, 1000), ANY));
        assert!(!admit(&mut l, req(8, 1000), ANY), "big builds hold slots");
        let kind = |cpu| l.lanes()[l.lane_of(&req(cpu, 0))].kind;
        assert_eq!((kind(2), kind(8)), (LaneKind::Pool, LaneKind::Slots));
        assert!(admit(&mut l, req(2, 500), ANY), "small work has its own lane");
        assert!(admit(&mut l, req(3, 500), ANY));
        assert!(!admit(&mut l, req(1, 0), ANY), "the small lane is full too");
        l.release(1);
        assert_eq!(l.pump(ANY), vec![3], "big builds keep their order");
    }

    #[test]
    fn a_lane_cap_holds_its_own_work_and_nobody_else() {
        let lanes = vec![lane("big=slots:32,min-cpu=4,max=2"), lane("small=pool:4")];
        let mut l = Ledger::new(lanes, 100_000, 0).unwrap();
        assert!(admit(&mut l, req(8, 0), ANY));
        assert!(admit(&mut l, req(8, 0), ANY));
        assert!(!admit(&mut l, req(8, 0), ANY), "slots are free but the cap is reached");
        assert!(admit(&mut l, req(2, 0), ANY), "the small lane is not held up");
        l.release(2);
        assert_eq!(l.pump(ANY), vec![3]);
    }

    #[test]
    fn a_request_goes_to_the_highest_threshold_that_takes_it() {
        let lanes = vec![
            lane("huge=slots,min-cpu=12"),
            lane("big=slots,min-cpu=4"),
            lane("small=pool:4"),
        ];
        let l = Ledger::new(lanes, 1000, 0).unwrap();
        let name = |cpu| l.lanes()[l.lane_of(&req(cpu, 0))].name.clone();
        assert_eq!(
            [name(0), name(3), name(4), name(11), name(16)],
            ["small", "small", "big", "big", "huge"]
        );
    }

    #[test]
    fn empty_host_admits_even_under_os_pressure() {
        let mut l = slots(4, 10_000, 1000);
        assert!(admit(&mut l, req(1, 4000), free(100)));
    }

    #[test]
    fn oversized_request_is_refused_not_queued_forever() {
        let mut l = slots(4, 1000, 0);
        assert!(matches!(l.submit(req(5, 0)), Admit::Refused(_)));
        assert!(matches!(l.submit(req(1, 1001)), Admit::Refused(_)));
    }

    #[test]
    fn a_default_size_fits_the_lane_that_takes_it() {
        // 8 cpu routes to `big`, which holds 4; 4 still routes there and fits.
        let lanes = vec![
            lane("wide=slots:16,min-cpu=2"),
            lane("big=slots:4,min-cpu=4"),
            lane("small=pool:4"),
        ];
        let mut l = Ledger::new(lanes, 1000, 0).unwrap();
        assert!(matches!(l.submit(req(8, 0)), Admit::Refused(_)), "a demand is refused");
        assert!(
            matches!(l.submit(req(1, 3000)), Admit::Refused(_)),
            "so is too much memory"
        );
        let fit = Request {
            fit: true,
            ..req(8, 3000)
        };
        assert!(admit(&mut l, fit, ANY));
        assert_eq!(
            l.leases().map(|(_, r)| (r.cpu, r.mem_mb)).collect::<Vec<_>>(),
            [(4, 1000)]
        );
    }

    #[test]
    fn duplicate_key_is_refused_while_held_or_queued() {
        let mut l = slots(1, 1000, 0);
        assert!(admit(&mut l, keyed("pr-1"), ANY));
        assert!(matches!(l.submit(keyed("pr-1")), Admit::Refused(m) if m.contains("lease 1")));
        assert!(!admit(&mut l, keyed("pr-2"), ANY));
        assert!(matches!(l.submit(keyed("pr-2")), Admit::Refused(_)));
        l.release(1);
        l.release(2);
        assert!(admit(&mut l, keyed("pr-1"), ANY));
    }

    #[test]
    fn releasing_a_queued_request_unblocks_those_behind_it() {
        let mut l = slots(2, 1000, 0);
        admit(&mut l, req(1, 0), ANY);
        admit(&mut l, req(2, 0), ANY); // queued head
        admit(&mut l, req(1, 0), ANY); // behind it
        l.release(2);
        assert_eq!(l.pump(ANY), vec![3]);
        l.release(99); // unknown: no-op
    }

    #[test]
    fn zero_cpu_counts_as_one() {
        let mut l = slots(1, 1000, 0);
        admit(&mut l, req(0, 0), ANY);
        assert_eq!(l.lane_use(0), LaneUse { used: 1, running: 1 });
    }
}
