//! Each decision is serialized before execution. Event IDs survive shrinking.
use futures::FutureExt;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::process::Command;

use rand::{rngs::StdRng, Rng, SeedableRng};
use serde::{Deserialize, Serialize};

use super::cluster::{create, send, Cluster};
use super::delivery::Interruption;
use super::storage::Counts;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
enum Mode {
    Normal,
    StaleReader,
    PrematureReply,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
enum Action {
    Clock { node: usize, delta: i64 },
    Create,
    Race { paused: usize, revision: u64 },
    Read { revision: u64 },
    Exhaust,
    Save { committed: bool },
    Outbox(Interruption),
    Delivery { late: bool, delay: i64 },
    Isolation { stalled: usize },
    Cron { due: i64, reverse: bool },
    Authority { failure: usize },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Schedule {
    seed: u64,
    mode: Mode,
    events: Vec<(usize, Action)>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Failure {
    step: usize,
    invariant: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Case {
    schedule: Schedule,
    expected: Option<Failure>,
}

struct Outcome {
    failure: Option<Failure>,
    trace: Vec<String>,
    counts: Counts,
    decisions: Vec<String>,
}

fn generate(seed: u64) -> Schedule {
    let mut rng = StdRng::seed_from_u64(seed ^ 0xcafe);
    let node = rng.gen_range(0..2);
    let mut actions = vec![
        Action::Clock {
            node,
            delta: rng.gen_range(100..800),
        },
        Action::Create,
        Action::Clock {
            node: 1 - node,
            delta: -rng.gen_range(1..100),
        },
        Action::Race {
            paused: rng.gen_range(0..2),
            revision: 2,
        },
        Action::Read {
            revision: rng.gen_range(2..=3),
        },
    ];
    actions.push(match seed % 6 {
        0 => Action::Exhaust,
        1 => Action::Save {
            committed: (seed / 6).is_multiple_of(2),
        },
        2 => Action::Outbox(
            [
                Interruption::Messages,
                Interruption::Timers,
                Interruption::Clear,
                Interruption::Process,
            ][(seed / 6 % 4) as usize],
        ),
        3 => Action::Delivery {
            late: (seed / 6).is_multiple_of(2),
            delay: rng.gen_range(1..1500),
        },
        4 => Action::Isolation {
            stalled: rng.gen_range(0..2),
        },
        _ => Action::Cron {
            due: rng.gen_range(18..39),
            reverse: rng.gen(),
        },
    });
    actions.push(Action::Authority {
        failure: (seed % 3) as usize,
    });
    Schedule {
        seed,
        mode: Mode::Normal,
        events: actions.into_iter().enumerate().collect(),
    }
}

async fn run(schedule: &Schedule, diagnostics: bool) -> Outcome {
    let mut c = Cluster::new(diagnostics);
    let mut failure = None;
    for &(step, action) in &schedule.events {
        c.db.log(format!("step={step} action={action:?}"));
        let result = AssertUnwindSafe(async {
            match action {
                Action::Clock { node, delta } => c.step_clock(node, delta),
                Action::Create => {
                    send(&mut c.nodes[0], &create("race")).await;
                }
                Action::Race { paused, revision } => {
                    c.race(paused, revision, schedule.mode == Mode::PrematureReply)
                        .await?
                }
                Action::Read { revision } => {
                    c.read(revision, schedule.mode == Mode::StaleReader).await?
                }
                Action::Exhaust => c.exhaust().await,
                Action::Save { committed } => c.failed_save(committed).await,
                Action::Outbox(fault) => c.interrupted(fault).await,
                Action::Delivery { late, delay } => c.redelivery(late, delay).await,
                Action::Isolation { stalled } => c.isolation(stalled).await,
                Action::Cron { due, reverse } => c.cron(due, reverse).await,
                Action::Authority { failure } => c.authority(failure).await,
            }
            Ok::<_, &'static str>(())
        })
        .catch_unwind()
        .await;
        let invariant = match result {
            Ok(Ok(())) => continue,
            Ok(Err(invariant)) => invariant.to_owned(),
            Err(reason) => {
                let text = reason
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| reason.downcast_ref::<&str>().copied())
                    .unwrap_or("panic");
                format!(
                    "assertion_{}",
                    super::model::trace_digest(&[text.to_owned()])
                )
            }
        };
        c.db.log(format!("step={step} invariant={invariant}"));
        failure = Some(Failure { step, invariant });
        break;
    }
    let trace = c.db.trace.lock().unwrap().clone();
    let counts = c.db.counts.lock().unwrap().clone();
    let decisions = c.db.decisions();
    Outcome {
        failure,
        trace,
        counts,
        decisions,
    }
}

async fn minimize(schedule: &Schedule, failure: &Failure) -> Case {
    let mut current = schedule.clone();
    let mut index = 0;
    while index < current.events.len() {
        // Clock deltas define the timeline of every retained request.
        if matches!(current.events[index].1, Action::Clock { .. }) {
            index += 1;
            continue;
        }
        let mut candidate = current.clone();
        candidate.events.remove(index);
        if run(&candidate, true).await.failure.as_ref() == Some(failure) {
            current = candidate;
            index = 0;
        } else {
            index += 1;
        }
    }
    Case {
        schedule: current,
        expected: Some(failure.clone()),
    }
}

fn verify_fresh_replay(case: &Case) {
    let Failure { step, invariant } = case.expected.as_ref().unwrap();
    let encoded = serde_json::to_string(&case).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "simulation::replay::replay_minimized_case",
            "--nocapture",
        ])
        .env("DURABLE_SIM_MINIMIZED", &encoded)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout)
        .contains(&format!("reproduced {invariant} at {step}")));
}

pub async fn check(seed: u64, counts: &mut Counts) -> String {
    let schedule = generate(seed);
    let recorded = run(&schedule, true).await;
    if let Some(failure) = &recorded.failure {
        let case = minimize(&schedule, failure).await;
        let path = format!("tests/fixtures/simulation/pipeline/known_defect_{seed}.json");
        let body = serde_json::to_string_pretty(&case).unwrap();
        if let Err(error) = std::fs::write(&path, &body) {
            eprintln!("failed to save {path}: {error}");
        }
        verify_fresh_replay(&case);
        panic!(
            "seed={seed} replay DURABLE_SIM_CASE={path}\n{}\n{body}",
            recorded.trace.join("\n")
        );
    }
    let silent = run(&schedule, false).await;
    assert!(silent.trace.is_empty());
    assert!(!recorded.trace.is_empty());
    assert_eq!(silent.failure, recorded.failure);
    assert_eq!(silent.decisions, recorded.decisions);
    assert_eq!(silent.counts, recorded.counts);
    for (name, n) in recorded.counts {
        *counts.entry(name).or_default() += n;
    }
    super::model::trace_digest(&recorded.trace)
}

pub fn coverage(counts: &Counts) {
    println!("pipeline interactions {counts:?}");
    for key in [
        "backward_step",
        "direct_fresh",
        "direct_missing",
        "direct_stale",
        "stale_cas",
        "direct_stale_then_conflict",
        "writer_reloaded",
        "exhausted",
        "before_commit",
        "after_commit",
        "partial_messages",
        "partial_timers",
        "clear_failed",
        "crash_after_publish",
        "outbox_recovered",
        "before_expiry",
        "after_expiry",
        "ack_loss_replacement",
        "reply_loss",
        "skew_delayed_wake",
        "isolated_progress",
        "cron_reordered_restart",
        "unavailable_head",
        "unavailable_chunk",
        "unavailable_revalidation",
    ] {
        assert!(
            counts.get(key).is_some_and(|n| *n > 0),
            "interaction did not fire: {key}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn negative_controls_minimize_and_replay_in_fresh_process() {
    for (mode, invariant, step) in [
        (Mode::StaleReader, "stale_terminal_read", 4),
        (Mode::PrematureReply, "reply_before_commit", 3),
    ] {
        let mut schedule = generate(3);
        schedule.mode = mode;
        let outcome = run(&schedule, true).await;
        let expected = Failure {
            step,
            invariant: invariant.into(),
        };
        assert_eq!(outcome.failure.as_ref(), Some(&expected));
        assert!(outcome.trace.iter().any(|s| s.contains(invariant)));
        let case = minimize(&schedule, &expected).await;
        assert!(case.schedule.events.len() < schedule.events.len());
        assert_eq!(case.schedule.events.len(), step + 1);
        verify_fresh_replay(&case);
        let mut fixed = case.schedule;
        fixed.mode = Mode::Normal;
        assert!(run(&fixed, true).await.failure.is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn replay_minimized_case() {
    if let Ok(json) = std::env::var("DURABLE_SIM_MINIMIZED") {
        let case: Case = serde_json::from_str(&json).unwrap();
        let outcome = run(&case.schedule, true).await;
        assert_eq!(
            outcome.failure,
            case.expected,
            "{}",
            outcome.trace.join("\n")
        );
        let failed = outcome.failure.unwrap();
        println!("reproduced {} at {}", failed.invariant, failed.step);
    } else {
        let fixture = Path::new("tests/fixtures/simulation/pipeline/terminal_read.json");
        let case: Case = serde_json::from_str(&std::fs::read_to_string(fixture).unwrap()).unwrap();
        assert!(case.expected.is_none());
        let outcome = run(&case.schedule, true).await;
        assert_eq!(outcome.failure, None);
        assert_eq!(outcome.counts.get("writer_reloaded"), Some(&1));
        assert_eq!(outcome.counts.get("direct_missing"), Some(&1));
    }
}

pub async fn replay_directory(known: bool) -> usize {
    let mut paths = std::fs::read_dir("tests/fixtures/simulation/pipeline")
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
                && path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("known_defect_")
                    == known
        })
        .collect::<Vec<_>>();
    paths.sort();
    for path in &paths {
        replay_fixture(path).await;
    }
    paths.len()
}

pub async fn replay_fixture(path: &Path) {
    let case: Case = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(case.schedule.mode, Mode::Normal);
    assert_eq!(
        case.expected.is_some(),
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("known_defect_")
    );
    let outcome = run(&case.schedule, true).await;
    assert_eq!(
        outcome.failure,
        case.expected,
        "{}",
        outcome.trace.join("\n")
    );
}
