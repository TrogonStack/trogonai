//! The host's budget, with no I/O: who holds what, who waits, and who goes next.
//!
//! Admission is FIFO with bounded backfill: when the head of the queue does not fit, a
//! later request that fits now may start, but only `max_bypass` times per head, so a
//! large build cannot starve behind a stream of small checks (EASY-style backfill
//! without runtime estimates; the bypass count stands in for the reservation).

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub type LeaseId = u64;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Request {
    pub cpu: u32,
    pub mem_mb: u64,
    /// Work key ("issue-123", "pr-2049-tests"). Two live holders of one key are refused.
    pub key: Option<String>,
    pub cwd: PathBuf,
    pub label: String,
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

#[derive(Debug)]
struct Waiting {
    id: LeaseId,
    req: Request,
    bypassed: u32,
}

#[derive(Debug)]
pub struct Ledger {
    cpu_total: u32,
    mem_total_mb: u64,
    reserve_mb: u64,
    max_bypass: u32,
    /// At most this many leases asking for `large_cpu` or more run at once. A request
    /// held back only by this cap does not block the queue: smaller work goes past it.
    max_large: Option<(u32, u32)>,
    /// `(tokens, large_cpu)`: leases asking for fewer than `large_cpu` CPUs share a
    /// jobserver of `tokens`, one slot each, on top of `cpu_total`; larger leases reserve
    /// slots from `cpu_total`. Small work never waits for big builds to finish. With
    /// `large_cpu = u32::MAX` every lease shares the jobserver (one slot each, so running
    /// leases never outnumber its tokens).
    small_pool: Option<(u32, u32)>,
    next_id: LeaseId,
    leases: BTreeMap<LeaseId, Request>,
    queue: VecDeque<Waiting>,
}

impl Ledger {
    pub fn new(cpu_total: u32, mem_total_mb: u64, reserve_mb: u64) -> Self {
        Self {
            cpu_total,
            mem_total_mb,
            reserve_mb,
            max_bypass: 0,
            max_large: None,
            small_pool: None,
            next_id: 1,
            leases: BTreeMap::new(),
            queue: VecDeque::new(),
        }
    }

    pub fn with_max_bypass(mut self, n: u32) -> Self {
        self.max_bypass = n;
        self
    }

    /// `Some((n, large_cpu))` caps concurrent leases asking for at least `large_cpu` CPUs at `n`.
    pub fn with_max_large(mut self, cap: Option<(u32, u32)>) -> Self {
        self.max_large = cap;
        self
    }

    /// `Some((tokens, large_cpu))` gives smaller leases their own jobserver lane.
    pub fn with_small_pool(mut self, lane: Option<(u32, u32)>) -> Self {
        self.small_pool = lane;
        self
    }

    fn in_small_lane(&self, req: &Request) -> bool {
        self.small_pool.is_some_and(|(_, large)| req.cpu < large)
    }

    /// The lease draws CPU from a jobserver rather than reserved slots.
    pub fn pooled(&self, req: &Request) -> bool {
        self.in_small_lane(req)
    }

    /// CPU `req`'s lane holds now, and the lane's size.
    fn lane(&self, req: &Request) -> (u32, u32) {
        let small = self.in_small_lane(req);
        let used = self
            .leases
            .values()
            .filter(|r| self.in_small_lane(r) == small)
            .map(|r| self.cost(r))
            .sum();
        let size = match self.small_pool {
            Some((tokens, _)) if small => tokens,
            _ => self.cpu_total,
        };
        (used, size)
    }

    /// `req` is large and the large-lease cap is already reached.
    fn capped(&self, req: &Request) -> bool {
        self.max_large.is_some_and(|(n, large)| {
            req.cpu >= large && self.leases.values().filter(|r| r.cpu >= large).count() as u32 >= n
        })
    }

    fn cost(&self, req: &Request) -> u32 {
        if self.pooled(req) { 1 } else { req.cpu }
    }

    pub fn cpu_total(&self) -> u32 {
        self.cpu_total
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

    pub fn used(&self) -> (u32, u64) {
        self.leases
            .values()
            .fold((0, 0), |(c, m), r| (c + self.cost(r), m + r.mem_mb))
    }

    /// Queues `req`; the caller runs [`Ledger::pump`] to grant it, so there is one grant path.
    pub fn submit(&mut self, mut req: Request) -> Admit {
        req.cpu = req.cpu.max(1);
        let cpu_too_big = self.cost(&req) > self.lane(&req).1;
        if cpu_too_big || req.mem_mb > self.mem_total_mb {
            return Admit::Refused(format!(
                "asks for {} cpu / {} MB but the host budget is {} cpu / {} MB",
                req.cpu, req.mem_mb, self.cpu_total, self.mem_total_mb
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
        self.queue.push_back(Waiting {
            id,
            req,
            bypassed: 0,
        });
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

    /// Grants the head while it fits, then backfills behind a blocked head.
    pub fn pump(&mut self, host: HostSignal) -> Vec<LeaseId> {
        let mut granted = Vec::new();
        // Memory the OS reported free has not yet been touched by leases granted in this pass.
        let mut avail = host.available_mb;
        loop {
            // Each lane (small pool, reserved slots) keeps its own FIFO head, so one lane
            // being full never holds up the other. Work held back only by the large-lease
            // cap is skipped: it waits in order for the cap, not in front of others.
            let mut heads = Vec::new();
            for i in 0..self.queue.len() {
                let req = &self.queue[i].req;
                let lane = self.in_small_lane(req);
                if !self.capped(req) && !heads.iter().any(|&(_, l)| l == lane) {
                    heads.push((i, lane));
                }
            }
            let Some(&(h, _)) = heads.first() else { break };
            let pick = heads
                .iter()
                .map(|&(i, _)| i)
                .find(|&i| self.fits(&self.queue[i].req, avail, host.pressured))
                .or_else(|| {
                    (self.queue[h].bypassed < self.max_bypass)
                        .then(|| {
                            (h + 1..self.queue.len())
                                .find(|&i| self.fits(&self.queue[i].req, avail, host.pressured))
                        })
                        .flatten()
                });
            let Some(at) = pick else { break };
            if !heads.iter().any(|&(i, _)| i == at) {
                self.queue[h].bypassed += 1;
            }
            let w = self.queue.remove(at).expect("index in range");
            avail = avail.map(|a| a.saturating_sub(w.req.mem_mb));
            self.leases.insert(w.id, w.req);
            granted.push(w.id);
        }
        granted
    }

    fn fits(&self, req: &Request, available_mb: Option<u64>, pressured: bool) -> bool {
        let mem = self.used().1;
        let (lane_used, lane_size) = self.lane(req);
        let cpu_ok = lane_used + self.cost(req) <= lane_size;
        let declared = cpu_ok && !self.capped(req) && mem + req.mem_mb <= self.mem_total_mb;
        // With nothing running, waiting on the OS can only wait forever, so admit anyway.
        let real = self.leases.is_empty()
            || (!pressured
                && available_mb.is_none_or(|a| a.saturating_sub(self.reserve_mb) >= req.mem_mb));
        declared && real
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(cpu: u32, mem_mb: u64) -> Request {
        Request {
            cpu,
            mem_mb,
            key: None,
            cwd: "/w".into(),
            label: "t".into(),
        }
    }

    fn keyed(key: &str) -> Request {
        Request {
            key: Some(key.into()),
            ..req(1, 0)
        }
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
        let mut l = Ledger::new(4, 1000, 0);
        assert!(admit(&mut l, req(2, 0), ANY));
        assert!(admit(&mut l, req(2, 0), ANY));
        assert!(!admit(&mut l, req(2, 0), ANY));
        l.release(1);
        assert_eq!(l.pump(ANY), vec![3]);
    }

    #[test]
    fn declared_memory_is_a_budget_too() {
        let mut l = Ledger::new(16, 1000, 0);
        assert!(admit(&mut l, req(1, 800), ANY));
        assert!(!admit(&mut l, req(1, 300), ANY));
    }

    #[test]
    fn strict_fifo_without_backfill() {
        let mut l = Ledger::new(4, 1000, 0);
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
    fn backfill_lets_small_work_past_a_blocked_head_a_bounded_number_of_times() {
        let mut l = Ledger::new(4, 1000, 0).with_max_bypass(2);
        admit(&mut l, req(3, 0), ANY); // 1 runs
        assert!(!admit(&mut l, req(4, 0), ANY)); // 2 head, blocked
        assert!(admit(&mut l, req(1, 0), ANY)); // 3 backfills (bypass 1)
        l.release(3);
        assert!(admit(&mut l, req(1, 0), ANY)); // 4 backfills (bypass 2)
        l.release(4);
        assert!(!admit(&mut l, req(1, 0), ANY), "head was bypassed enough");
        l.release(1);
        assert_eq!(l.pump(ANY), vec![2]);
    }

    #[test]
    fn real_memory_pressure_holds_the_queue() {
        let mut l = Ledger::new(16, 100_000, 1000);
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
        let mut l = Ledger::new(16, 100_000, 0);
        assert!(
            admit(&mut l, req(1, 0), pressured),
            "idle host must make progress"
        );
        assert!(!admit(&mut l, req(1, 0), pressured));
        assert_eq!(l.pump(free(100_000)), vec![2]);
    }

    #[test]
    fn one_pump_does_not_spend_the_same_free_memory_twice() {
        let mut l = Ledger::new(24, 100_000, 0);
        admit(&mut l, req(8, 0), ANY);
        admit(&mut l, req(16, 0), ANY);
        assert!(!admit(&mut l, req(8, 3000), ANY));
        assert!(!admit(&mut l, req(8, 3000), ANY));
        l.release(2);
        // 5 GB free covers one 3 GB job, not two.
        assert_eq!(l.pump(free(5000)), vec![3]);
    }

    #[test]
    fn jobserver_mode_charges_one_slot_per_lease() {
        let mut l = Ledger::new(4, 10_000, 0).with_small_pool(Some((4, u32::MAX)));
        for _ in 0..4 {
            assert!(
                admit(&mut l, req(8, 1000), ANY),
                "cpu is the pool's to share"
            );
        }
        assert!(!admit(&mut l, req(1, 0), ANY), "more leases than tokens");
    }

    #[test]
    fn large_cap_runs_big_builds_in_waves_while_small_work_starts() {
        let mut l = Ledger::new(16, 100_000, 0)
            .with_small_pool(Some((16, u32::MAX)))
            .with_max_large(Some((2, 4)));
        assert!(admit(&mut l, req(8, 1000), ANY));
        assert!(admit(&mut l, req(8, 1000), ANY));
        assert!(!admit(&mut l, req(8, 1000), ANY), "third large waits");
        assert!(!admit(&mut l, req(8, 1000), ANY));
        assert!(
            admit(&mut l, req(2, 500), ANY),
            "small work is not stuck behind it"
        );
        l.release(1);
        assert_eq!(l.pump(ANY), vec![3], "larges keep their order");
    }

    #[test]
    fn backfill_cannot_start_a_large_lease_past_the_cap() {
        let mut l = Ledger::new(4, 100_000, 0)
            .with_max_bypass(4)
            .with_max_large(Some((1, 2)));
        assert!(admit(&mut l, req(2, 0), ANY));
        assert!(
            !admit(&mut l, req(3, 0), ANY),
            "head: too big for the slots left"
        );
        assert!(
            !admit(&mut l, req(2, 0), ANY),
            "fits the slots, but the cap is full"
        );
        assert!(admit(&mut l, req(1, 0), ANY), "small work still backfills");
    }

    #[test]
    fn small_pool_lets_small_work_start_beside_full_slots() {
        let mut l = Ledger::new(16, 100_000, 0).with_small_pool(Some((2, 4)));
        assert!(admit(&mut l, req(8, 1000), ANY));
        assert!(admit(&mut l, req(8, 1000), ANY));
        assert!(!admit(&mut l, req(8, 1000), ANY), "big builds hold slots");
        assert!(l.pooled(&req(2, 0)) && !l.pooled(&req(8, 0)));
        assert!(
            admit(&mut l, req(2, 500), ANY),
            "small work has its own lane"
        );
        assert!(admit(&mut l, req(3, 500), ANY));
        assert!(!admit(&mut l, req(1, 0), ANY), "the small lane is full too");
    }

    #[test]
    fn empty_host_admits_even_under_os_pressure() {
        let mut l = Ledger::new(4, 10_000, 1000);
        assert!(admit(&mut l, req(1, 4000), free(100)));
    }

    #[test]
    fn oversized_request_is_refused_not_queued_forever() {
        let mut l = Ledger::new(4, 1000, 0);
        assert!(matches!(l.submit(req(5, 0)), Admit::Refused(_)));
        assert!(matches!(l.submit(req(1, 1001)), Admit::Refused(_)));
    }

    #[test]
    fn duplicate_key_is_refused_while_held_or_queued() {
        let mut l = Ledger::new(1, 1000, 0);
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
        let mut l = Ledger::new(2, 1000, 0);
        admit(&mut l, req(1, 0), ANY);
        admit(&mut l, req(2, 0), ANY); // queued head
        admit(&mut l, req(1, 0), ANY); // behind it
        l.release(2);
        assert_eq!(l.pump(ANY), vec![3]);
        l.release(99); // unknown: no-op
    }

    #[test]
    fn zero_cpu_counts_as_one() {
        let mut l = Ledger::new(1, 1000, 0);
        admit(&mut l, req(0, 0), ANY);
        assert_eq!(l.used().0, 1);
    }
}
