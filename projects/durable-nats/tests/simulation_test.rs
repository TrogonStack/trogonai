//! Seeded deterministic simulation of the durable engine.
//!
//! The simulator drives the production handler through the production request
//! pipeline with an in-memory store, a controllable clock, simulated workers,
//! and a scripted broker. It explores bounded fault schedules and checks the
//! engine's terminal, fencing, timer, interruption, and progress guarantees.

mod simulation;

use simulation::drift;

use std::future::Future;
use std::path::Path;

use simulation::engine::SimEngine;
use simulation::fixtures::{self, Case};
use simulation::model::{Bounds, Event, Failure, FaultStats, Mode, RunConfig, Workload};
use simulation::schedule::{self, Aggregate};

const DEFAULT_SEEDS: u64 = 24;
const DEFAULT_EVENTS: usize = 64;
const SELF_CHECK_FIXTURE: &str = "self_check_broken_worker";
const DRIFT_START_MS: i64 = 4_000_000_000_000;

fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
        .block_on(future)
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
}

fn bounds() -> Bounds {
    Bounds {
        events: env_u64("DURABLE_SIM_EVENTS")
            .map(|value| value as usize)
            .unwrap_or(DEFAULT_EVENTS),
        ..Bounds::default()
    }
}

fn seed_plan() -> Vec<u64> {
    if let Some(seed) = env_u64("DURABLE_SIM_SEED") {
        return vec![seed];
    }
    let start = env_u64("DURABLE_SIM_SEED_START").unwrap_or(0);
    let Some(value) = std::env::var("DURABLE_SIM_SEEDS").ok() else {
        return (start..start + DEFAULT_SEEDS).collect();
    };
    if let Some((range_start, range_end)) = value.split_once("..") {
        let range_start: u64 = range_start.parse().unwrap_or(start);
        let range_end: u64 = range_end.parse().unwrap_or(range_start + DEFAULT_SEEDS);
        return (range_start..range_end).collect();
    }
    let count: u64 = value.parse().unwrap_or(DEFAULT_SEEDS);
    (start..start + count).collect()
}

fn print_stats(stats: &FaultStats) {
    println!(
        "simulation faults crashes={} ({} in-flight) duplicates={} ({}) lost_replies={} ({}) clock_advances={} ({}) stale_rejected={} ({}) timer_wakes={} recovery_sweeps={} lease_replacements={} client_settles={} releases={} sweeps={} terminal_readbacks={}",
        stats.crashes,
        stats.crashes_inflight,
        stats.duplicates,
        stats.duplicates_inflight,
        stats.lost_replies,
        stats.lost_replies_inflight,
        stats.clock_advances,
        stats.clock_advances_inflight,
        stats.stale_rejected,
        stats.stale_rejected_inflight,
        stats.timer_wakes,
        stats.recovery_sweeps,
        stats.lease_replacements,
        stats.client_settles,
        stats.releases,
        stats.sweeps,
        stats.terminal_readbacks
    );
    println!(
        "simulation stale kept_old_workers={} (non-idempotent {}) heartbeats={} fences={} suspends={} releases={} fulfills={} acquires={} foreign_heartbeats={} stale_version_heartbeats={}",
        stats.kept_old_workers,
        stats.non_idempotent_zombies,
        stats.stale_heartbeats,
        stats.stale_fences,
        stats.stale_suspends,
        stats.stale_releases,
        stats.stale_fulfills,
        stats.stale_acquires,
        stats.foreign_heartbeats,
        stats.stale_version_heartbeats
    );
    println!(
        "simulation timeouts early_lease={} early_retry={} duplicate_lease={} duplicate_retry={} stale_lease={} stale_retry={} (during newer acquisition {})",
        stats.early_lease_timeouts,
        stats.early_retry_timeouts,
        stats.duplicate_lease_timeouts,
        stats.duplicate_retry_timeouts,
        stats.stale_lease_timeouts,
        stats.stale_retry_timeouts,
        stats.stale_retry_timeouts_acquired
    );
    println!(
        "simulation probes expired_promise_acquires={} state_mismatched_timeouts={}",
        stats.expired_promise_acquires, stats.state_mismatched_timeouts
    );
}

fn replay_seed_command(seed: u64, events: usize) -> String {
    format!(
        "DURABLE_SIM_SEED={seed} DURABLE_SIM_EVENTS={events} mise exec -- cargo test --locked --test simulation_test -- --nocapture"
    )
}

fn replay_case_command(name: &str) -> String {
    format!(
        "DURABLE_SIM_CASE={} mise exec -- cargo test --locked --test simulation_test replay_stored_cases -- --nocapture",
        fixtures::fixture_path(name).display()
    )
}

fn report_failure(failure: &Failure, minimized: Option<(&RunConfig, &Failure)>) {
    eprintln!(
        "simulation failure seed={} invariant={} detail={}",
        failure.config.seed, failure.violation.invariant, failure.violation.detail
    );
    eprintln!("bounds: {:?}", failure.config.bounds);
    let trace = minimized.map_or(&failure.trace, |(_, failed)| &failed.trace);
    eprintln!("{}", trace.join("\n"));
    eprintln!(
        "replay seed: {}",
        replay_seed_command(failure.config.seed, failure.config.bounds.events)
    );
    if let Some((config, minimized_failure)) = minimized {
        eprintln!(
            "minimized events: {} (from {}), invariant {}",
            config.events.len(),
            failure.config.events.len(),
            minimized_failure.violation.invariant
        );
        eprintln!("minimized schedule: {:#?}", config.events);
    }
}

fn handle_failure(failure: Failure) -> ! {
    let invariant = failure.violation.invariant.clone();
    let (minimized, minimized_failure) = block_on(schedule::minimize(&failure.config, &invariant));
    let name = format!(
        "failure_{}_{}",
        failure.config.seed,
        invariant.replace(|c: char| !c.is_ascii_alphanumeric(), "_")
    );
    let case = Case::new(
        &name,
        &minimized,
        Some(invariant.clone()),
        "Automatically minimized simulator failure.",
    );
    if let Err(error) = fixtures::write_case(&case) {
        eprintln!("could not write minimized case: {error}");
    }
    report_failure(
        &failure,
        Some((&minimized, minimized_failure.as_ref().unwrap_or(&failure))),
    );
    eprintln!(
        "minimized case: {}",
        fixtures::fixture_path(&name).display()
    );
    eprintln!("replay case: {}", replay_case_command(&name));
    panic!(
        "simulator invariant {invariant} failed for seed {}",
        failure.config.seed
    );
}

fn assert_fault_coverage(stats: &FaultStats) {
    let checks = [
        ("crashes", stats.crashes, stats.crashes_inflight),
        ("duplicates", stats.duplicates, stats.duplicates_inflight),
        (
            "lost replies",
            stats.lost_replies,
            stats.lost_replies_inflight,
        ),
        (
            "clock advances",
            stats.clock_advances,
            stats.clock_advances_inflight,
        ),
        (
            "stale requests rejected",
            stats.stale_rejected,
            stats.stale_rejected_inflight,
        ),
    ];
    for (name, occurred, in_flight) in checks {
        assert!(occurred > 0, "fault kind {name} never occurred");
        assert!(
            in_flight > 0,
            "fault kind {name} never coincided with in-flight work"
        );
    }
    assert!(stats.timer_wakes > 0, "timer wakes never occurred");
    assert!(stats.recovery_sweeps > 0, "recovery sweeps never occurred");
    assert!(
        stats.lease_replacements > 0,
        "lease replacements never occurred"
    );
    let zombie_checks = [
        ("replaced workers kept running", stats.kept_old_workers),
        (
            "replaced workers kept running on non-idempotent work",
            stats.non_idempotent_zombies,
        ),
        (
            "stale heartbeats after reacquisition",
            stats.stale_heartbeats,
        ),
        ("stale fences after reacquisition", stats.stale_fences),
        ("stale suspends after reacquisition", stats.stale_suspends),
        ("stale releases after reacquisition", stats.stale_releases),
        ("stale fulfills after reacquisition", stats.stale_fulfills),
        ("stale acquires", stats.stale_acquires),
        ("foreign heartbeats", stats.foreign_heartbeats),
        ("stale version heartbeats", stats.stale_version_heartbeats),
        ("early lease timeouts", stats.early_lease_timeouts),
        ("early retry timeouts", stats.early_retry_timeouts),
        ("duplicate lease timeouts", stats.duplicate_lease_timeouts),
        ("duplicate retry timeouts", stats.duplicate_retry_timeouts),
        ("stale lease timeouts", stats.stale_lease_timeouts),
        ("stale retry timeouts", stats.stale_retry_timeouts),
        (
            "retry timeouts during a newer acquisition",
            stats.stale_retry_timeouts_acquired,
        ),
        (
            "acquires after the promise deadline",
            stats.expired_promise_acquires,
        ),
        (
            "timeouts addressed to the other armed state",
            stats.state_mismatched_timeouts,
        ),
    ];
    for (name, occurred) in zombie_checks {
        assert!(occurred > 0, "fault kind {name} never occurred");
    }
}

#[test]
fn default_seed_range_is_deterministic_and_faults_fire() {
    let seeds = seed_plan();
    let bounds = bounds();
    let single = std::env::var("DURABLE_SIM_SEED").is_ok();
    let mut aggregate = Aggregate::default();
    let check_interactions = seeds == (0..DEFAULT_SEEDS).collect::<Vec<_>>();
    let mut counts = Default::default();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let mut pipeline_digests = Vec::new();
    assert!(!seeds.is_empty(), "empty seed plan");
    println!("seed range {}..={}", seeds[0], seeds.last().unwrap());
    for seed in seeds {
        pipeline_digests.push(runtime.block_on(simulation::replay::check(seed, &mut counts)));
        let config = schedule::config_for_seed(seed, bounds);
        match block_on(schedule::run_schedule(config)) {
            Ok(report) => {
                aggregate.stats.merge(&report.stats);
                aggregate.trace_digests.push(report.trace_digest);
            }
            Err(failure) => handle_failure(failure),
        }
    }
    let mut combined = String::new();
    for digest in &aggregate.trace_digests {
        combined.push_str(digest);
        combined.push('\n');
    }
    aggregate.digest = simulation::model::trace_digest(&[combined]);
    println!(
        "simulation seeds={} events={} trace_digest={}",
        aggregate.trace_digests.len(),
        bounds.events,
        aggregate.digest
    );
    println!(
        "pipeline trace_digest={}",
        simulation::model::trace_digest(&pipeline_digests)
    );
    print_stats(&aggregate.stats);
    if check_interactions {
        simulation::replay::coverage(&counts);
    }
    if !single {
        assert_fault_coverage(&aggregate.stats);
    }
}

#[test]
fn broken_worker_self_check_is_found_minimized_and_replayed() {
    let bounds = Bounds {
        events: DEFAULT_EVENTS,
        ..Bounds::default()
    };
    let mut found: Option<Failure> = None;
    for seed in 0..64 {
        let mut config = schedule::config_for_seed(seed, bounds);
        config.mode = Mode::BrokenWorker;
        if let Err(failure) = block_on(schedule::run_schedule(config)) {
            assert_eq!(failure.violation.invariant, "effect_invocations");
            found = Some(failure);
            break;
        }
    }
    let failure = found.expect("broken worker must produce a failing schedule");
    let original_events = failure.config.events.len();
    let (minimized, minimized_failure) =
        block_on(schedule::minimize(&failure.config, "effect_invocations"));
    let minimized_failure = minimized_failure.expect("minimized schedule must still fail");
    assert_eq!(minimized_failure.violation.invariant, "effect_invocations");
    assert!(
        minimized.events.len() < original_events,
        "minimization must shrink the schedule"
    );
    assert!(
        minimized.events.len() <= 12,
        "minimized schedule should be short, got {} events",
        minimized.events.len()
    );
    println!(
        "self-check minimized events: {original_events} -> {}",
        minimized.events.len()
    );
    println!(
        "self-check replay: {}",
        replay_case_command(SELF_CHECK_FIXTURE)
    );

    if std::env::var("DURABLE_SIM_WRITE_SELF_CHECK").is_ok() {
        let case = Case::new(
            SELF_CHECK_FIXTURE,
            &minimized,
            Some("effect_invocations".to_owned()),
            "Self-check: a deliberately broken worker ignores a pending in-flight marker. This is not an engine defect.",
        );
        fixtures::write_case(&case).expect("write self-check fixture");
    }

    let stored = fixtures::load_cases()
        .into_iter()
        .find(|case| case.name == SELF_CHECK_FIXTURE)
        .unwrap_or_else(|| {
            panic!(
                "missing fixture {}; run with DURABLE_SIM_WRITE_SELF_CHECK=1 once",
                fixtures::fixture_path(SELF_CHECK_FIXTURE).display()
            )
        });
    assert_eq!(stored.mode, Mode::BrokenWorker);
    assert_eq!(
        stored.expected_invariant.as_deref(),
        Some("effect_invocations")
    );
    let replay = block_on(schedule::run_schedule(stored.config()));
    let replay_failure = replay.expect_err("self-check fixture must fail");
    assert_eq!(replay_failure.violation.invariant, "effect_invocations");
    assert!(
        stored.events.len() <= 12,
        "stored self-check case should be short"
    );
}

fn run_case(case: &Case) {
    let result = block_on(schedule::run_schedule(case.config()));
    match (&case.expected_invariant, result) {
        (Some(expected), Err(failure)) => {
            assert_eq!(
                &failure.violation.invariant, expected,
                "case {} failed a different invariant: {}",
                case.name, failure.violation.detail
            );
            println!(
                "case {} reproduced {} with {} events",
                case.name,
                expected,
                case.events.len()
            );
        }
        (Some(expected), Ok(_)) => {
            panic!("case {} did not reproduce {expected}", case.name);
        }
        (None, Ok(_)) => println!("case {} passed", case.name),
        (None, Err(failure)) => {
            panic!(
                "case {} unexpectedly failed {}: {}",
                case.name, failure.violation.invariant, failure.violation.detail
            );
        }
    }
}

#[test]
fn replay_stored_cases() {
    let only = std::env::var("DURABLE_SIM_CASE").ok();
    if let Some(path) = only.as_deref().map(Path::new) {
        if path.parent().is_some_and(|p| p.ends_with("pipeline")) {
            return block_on(simulation::replay::replay_fixture(path));
        }
    }
    if only.is_none() {
        assert!(block_on(simulation::replay::replay_directory(false)) > 0);
    }
    let mut cases = fixtures::load_cases();
    if let Some(path) = only {
        let name = Path::new(&path)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(&path)
            .to_owned();
        cases.retain(|case| case.name == name);
        assert!(!cases.is_empty(), "no stored case named {name}");
    }
    let mut ran = 0;
    for case in &cases {
        if case.name.starts_with("known_defect_") {
            continue;
        }
        if case.name.starts_with("self_check_") {
            assert_eq!(case.mode, Mode::BrokenWorker);
        }
        run_case(case);
        ran += 1;
    }
    assert!(ran > 0, "no simulation fixtures were replayed");
}

#[test]
#[ignore = "replays a stored case that demonstrates a real engine defect"]
fn replay_known_defect_cases() {
    let mut executed = block_on(simulation::replay::replay_directory(true));
    for case in fixtures::load_cases() {
        if case.name.starts_with("known_defect_") {
            run_case(&case);
            executed += 1;
        }
    }
    println!("known defects replayed={executed}");
    if executed == 0 {
        println!("empty known-defect set, no defect coverage");
    }
}

fn crash_replacement_config() -> RunConfig {
    let events = vec![
        Event::Deliver { slot: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::Deliver { slot: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::Crash { worker: 0 },
        Event::Replace { slot: 0 },
        Event::WorkerRequest { worker: 3 },
        Event::WorkerRequest { worker: 3 },
        Event::Deliver { slot: 0 },
        Event::WorkerRequest { worker: 3 },
        Event::WorkerRequest { worker: 3 },
    ];
    RunConfig {
        seed: 7,
        workload: Workload::NonIdempotent,
        bounds: Bounds::default(),
        mode: Mode::Normal,
        events,
    }
}

fn duplicate_after_completion_config() -> RunConfig {
    let mut events = vec![
        Event::Deliver { slot: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::Deliver { slot: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::Deliver { slot: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::Deliver { slot: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::Deliver { slot: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::Duplicate { worker: 0 },
        Event::WorkerRequest { worker: 0 },
        Event::Duplicate { worker: 0 },
        Event::WorkerRequest { worker: 0 },
    ];
    events.shrink_to_fit();
    RunConfig {
        seed: 11,
        workload: Workload::Sequential { steps: 2 },
        bounds: Bounds::default(),
        mode: Mode::Normal,
        events,
    }
}

async fn drift_against_broker(config: RunConfig) -> anyhow::Result<()> {
    use testcontainers::core::{IntoContainerPort, WaitFor};
    use testcontainers::{GenericImage, ImageExt};
    use trogon_nats::test_support::{published_port, start_tied};

    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await?;
    let port = published_port(&container, 4222).await;
    let nc = {
        let __nats_address = format!("nats://127.0.0.1:{port}");
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    let js = async_nats::jetstream::new(nc.clone());
    durable_nats::stream::ensure_stream(&js, 1).await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;

    let expected = drift::capture(config.clone(), SimEngine::with_start(DRIFT_START_MS)).await?;
    let engine = simulation::engine::NatsEngine::with_start(&nc, &js, &kv, DRIFT_START_MS);
    let actual = drift::capture(config, engine).await?;
    drift::compare(&expected, &actual)?;
    println!(
        "broker replay matched public history, broker trace_digest={}",
        actual.report.trace_digest
    );
    container.rm().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker with NATS scheduler support"]
async fn drift_crash_mid_step_matches_real_broker() -> anyhow::Result<()> {
    drift_against_broker(crash_replacement_config()).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker with NATS scheduler support"]
async fn drift_duplicate_after_completion_matches_real_broker() -> anyhow::Result<()> {
    drift_against_broker(duplicate_after_completion_config()).await
}
