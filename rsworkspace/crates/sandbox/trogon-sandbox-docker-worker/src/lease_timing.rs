//! Per-lease phase timings for the dispatch and cleanup paths, logged once
//! per dispatch or cleanup.

use std::fmt::Write as _;
use std::future::Future;
use std::sync::Mutex;
use std::time::{Duration, Instant};

tokio::task_local! {
    static CLOCK: LeaseClock;
}

struct LeaseClock {
    start: Instant,
    state: Mutex<(Instant, Vec<(&'static str, Duration)>)>,
}

/// Records the time since the previous mark as the duration of `phase`.
/// Outside a timed dispatch this does nothing.
pub(crate) fn mark(phase: &'static str) {
    let _ = CLOCK.try_with(|clock| {
        let now = Instant::now();
        let mut state = clock.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let since = now.duration_since(state.0);
        state.0 = now;
        state.1.push((phase, since));
    });
}

/// Runs `work` with a fresh clock, so marks inside it are recorded.
pub(crate) async fn scoped<F: Future>(work: F) -> F::Output {
    let start = Instant::now();
    let clock = LeaseClock {
        start,
        state: Mutex::new((start, Vec::new())),
    };
    CLOCK.scope(clock, work).await
}

/// Formats the phases recorded so far, with the time since the scope began.
fn snapshot() -> Option<(Duration, String)> {
    CLOCK
        .try_with(|clock| {
            let state = clock.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut phases = String::new();
            for (phase, took) in &state.1 {
                if !phases.is_empty() {
                    phases.push(' ');
                }
                let _ = write!(phases, "{phase}={:.1}", took.as_secs_f64() * 1000.0);
            }
            (clock.start.elapsed(), phases)
        })
        .ok()
}

/// Logs one line with every phase recorded for this cleanup.
pub(crate) fn report_cleanup(lease_id: &str, outcome: &'static str) {
    if let Some((total, phases)) = snapshot() {
        tracing::info!(
            lease_id,
            outcome,
            total_ms = format_args!("{:.1}", total.as_secs_f64() * 1000.0),
            phases = %phases,
            "lease cleanup timing"
        );
    }
}

/// Logs one line with every phase recorded for this dispatch.
pub(crate) fn report(lease_id: &str, outcome: &'static str) {
    if let Some((total, phases)) = snapshot() {
        tracing::info!(
            lease_id,
            outcome,
            total_ms = format_args!("{:.1}", total.as_secs_f64() * 1000.0),
            phases = %phases,
            "lease dispatch timing"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn marks_record_consecutive_phases_only_inside_a_timed_dispatch() {
        mark("ignored");
        let (total, phases) = scoped(async {
            mark("first");
            tokio::time::sleep(Duration::from_millis(5)).await;
            mark("second");
            snapshot()
        })
        .await
        .expect("inside a scope");
        let names: Vec<_> = phases
            .split(' ')
            .map(|p| p.split('=').next().unwrap_or_default())
            .collect();
        assert_eq!(names, ["first", "second"]);
        assert!(total >= Duration::from_millis(5));
        assert!(snapshot().is_none());
    }
}
