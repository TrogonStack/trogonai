//! Seeded schedule generation, execution, aggregation, and minimization.

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use super::engine::Engine;
use super::model::{
    Bounds, Event, Failure, FaultStats, Mode, RunConfig, RunReport, Simulator, TimeoutKind,
    Workload,
};

fn timeout_kind(rng: &mut StdRng) -> TimeoutKind {
    if rng.gen_range(0..2) == 0 {
        TimeoutKind::Lease
    } else {
        TimeoutKind::Retry
    }
}

pub fn config_for_seed(seed: u64, bounds: Bounds) -> RunConfig {
    let workload = match seed % 5 {
        0 => Workload::Sequential { steps: 2 },
        1 => Workload::Sequential { steps: 3 },
        2 => Workload::TimerWait,
        3 => Workload::ExternalWait,
        _ => Workload::NonIdempotent,
    };
    let mut rng = StdRng::seed_from_u64(seed ^ 0x5eed_5eed_5eed_5eed);
    let mut events = vec![
        Event::Deliver { slot: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::Deliver { slot: 1 },
        Event::WorkerRequest { worker: 1 },
        Event::WorkerRequest { worker: 1 },
    ];
    for _ in events.len()..bounds.events {
        let roll: u32 = rng.gen_range(0..100);
        let event = match roll {
            0..14 => Event::WorkerRequest {
                worker: rng.gen_range(0..6),
            },
            14..24 => Event::Deliver {
                slot: rng.gen_range(0..3),
            },
            24..30 => Event::Crash {
                worker: rng.gen_range(0..6),
            },
            30..36 => Event::Replace {
                slot: rng.gen_range(0..3),
            },
            36..43 => Event::ReplaceKeepOld {
                slot: rng.gen_range(0..3),
            },
            43..49 => Event::Duplicate {
                worker: rng.gen_range(0..6),
            },
            49..55 => Event::DropReply {
                worker: rng.gen_range(0..6),
            },
            55..63 => {
                let steps = [1_i64, 500, 1_000, 5_000, 15_000, 30_000];
                Event::AdvanceClock {
                    millis: steps[rng.gen_range(0..steps.len())],
                }
            }
            63..69 => Event::TimerSweep,
            69..73 => Event::RecoverySweep,
            73..77 => Event::SettleExternal,
            77..81 => Event::Release {
                worker: rng.gen_range(0..6),
            },
            81..87 => Event::ZombieRequest {
                slot: rng.gen_range(0..3),
            },
            87..89 => Event::ZombieRelease {
                slot: rng.gen_range(0..3),
            },
            89..91 => Event::ZombieFence {
                slot: rng.gen_range(0..3),
            },
            91..94 => Event::EarlyTimeout {
                timeout: timeout_kind(&mut rng),
            },
            94..96 => Event::DuplicateTimeout {
                timeout: timeout_kind(&mut rng),
            },
            96..97 => Event::StaleTimeout {
                timeout: timeout_kind(&mut rng),
            },
            97..98 => Event::StaleAcquire {
                worker: rng.gen_range(0..6),
            },
            98..99 => Event::OwnerHeartbeat {
                worker: rng.gen_range(0..6),
            },
            99..100 => Event::ForeignHeartbeat {
                worker: rng.gen_range(0..6),
            },
            _ => Event::WorkerRequest {
                worker: rng.gen_range(0..6),
            },
        };
        events.push(event);
    }
    if bounds.events >= 2 {
        events.truncate(bounds.events - 2);
        events.push(Event::ExpiredPromiseAcquire);
        events.push(Event::TimeoutStateProbe);
    }
    RunConfig {
        seed,
        workload,
        bounds,
        mode: Mode::Normal,
        events,
    }
}

pub async fn run_schedule(config: RunConfig) -> Result<RunReport, Failure> {
    Simulator::new(config).run().await
}

pub async fn run_schedule_with_engine<E: Engine>(
    config: RunConfig,
    engine: E,
) -> Result<RunReport, Failure> {
    Simulator::with_engine(config, engine).run().await
}

pub fn same_failure(failure: &Failure, invariant: &str) -> bool {
    failure.violation.invariant == invariant
}

/// Delta-debugs the event list while the same invariant keeps failing.
pub async fn minimize(config: &RunConfig, invariant: &str) -> (RunConfig, Option<Failure>) {
    let mut current = config.clone();
    let mut current_failure = run_schedule(current.clone()).await.err();
    if !current_failure
        .as_ref()
        .is_some_and(|failure| same_failure(failure, invariant))
    {
        return (current, None);
    }

    let mut chunk = 2usize;
    while current.events.len() >= 2 {
        let chunk_size = current.events.len().div_ceil(chunk);
        let mut reduced = false;
        let mut start = 0;
        while start < current.events.len() {
            let end = (start + chunk_size).min(current.events.len());
            let mut candidate = current.clone();
            candidate.events.drain(start..end);
            if candidate.events.is_empty() {
                start = end;
                continue;
            }
            match run_schedule(candidate.clone()).await {
                Err(failure) if same_failure(&failure, invariant) => {
                    current = candidate;
                    current_failure = Some(failure);
                    chunk = (chunk - 1).max(2);
                    reduced = true;
                    break;
                }
                _ => start = end,
            }
        }
        if !reduced {
            if chunk >= current.events.len() {
                break;
            }
            chunk = (chunk * 2).min(current.events.len());
        }
    }

    let mut index = 0;
    while index < current.events.len() {
        let mut candidate = current.clone();
        candidate.events.remove(index);
        if candidate.events.is_empty() {
            break;
        }
        match run_schedule(candidate.clone()).await {
            Err(failure) if same_failure(&failure, invariant) => {
                current = candidate;
                current_failure = Some(failure);
            }
            _ => index += 1,
        }
    }
    (current, current_failure)
}

#[derive(Debug, Clone, Default)]
pub struct Aggregate {
    pub stats: FaultStats,
    pub digest: String,
    pub trace_digests: Vec<String>,
}
