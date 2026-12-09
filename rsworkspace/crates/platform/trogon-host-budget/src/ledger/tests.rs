use super::*;
use crate::lane::{LaneKind, lane};

fn req(cpu: u32, mem_mb: u64) -> Request {
    Request {
        cpu,
        mem_mb,
        key: None,
        cwd: "/w".into(),
        target_dir: None,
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
fn a_big_build_waiting_on_memory_is_not_passed_by_small_work() {
    let mut l = Ledger::new(vec![lane("big=slots:16,min-cpu=4"), lane("small=pool:4")], 4000, 0).unwrap();
    assert!(admit(&mut l, req(2, 1000), ANY));
    assert!(admit(&mut l, req(2, 1000), ANY));
    assert!(!admit(&mut l, req(8, 3000), ANY), "2000 MB is in use");
    assert!(
        admit(&mut l, req(2, 0), ANY),
        "work that declares no memory still starts"
    );
    assert!(
        !admit(&mut l, req(2, 1000), ANY),
        "small work took the memory the big build waits for"
    );
    l.release(1);
    assert_eq!(l.pump(ANY), vec![3], "the big build goes first");
    l.release(2);
    assert_eq!(l.pump(ANY), vec![5]);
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

#[test]
fn a_held_lease_starts_at_once_and_counts_against_queued_work() {
    let mut l = slots(4, 1000, 0);
    assert!(admit(&mut l, req(4, 800), ANY));
    // The holder already runs: it is leased even with every slot and most memory taken,
    // cut to what the lane and the budget hold.
    let held = l
        .hold(Request {
            key: Some("harness".into()),
            ..req(8, 5000)
        })
        .unwrap();
    assert_eq!(l.get(held).map(|r| (r.cpu, r.mem_mb)), Some((4, 1000)));
    assert!(l.hold(keyed("harness")).is_err(), "two holders of one key");
    l.release(1);
    // Work submitted now waits for the held CPU.
    assert!(!admit(&mut l, req(1, 0), ANY));
    l.release(held);
    assert_eq!(l.pump(ANY), vec![held + 1]);
    // A holder that asks for no CPU holds memory only: every slot stays free for builds.
    let memory_only = l.hold(req(0, 500)).unwrap();
    assert_eq!(l.lane_use(0), LaneUse { used: 1, running: 1 });
    assert_eq!(l.mem_used_mb(), 500);
    l.release(memory_only);
}
