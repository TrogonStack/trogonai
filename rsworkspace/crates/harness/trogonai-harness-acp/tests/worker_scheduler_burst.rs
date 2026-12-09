#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! Finite scheduler pressure through durable intake, actual runtime and provider streams.

#[path = "support/worker_scheduler_burst.rs"]
mod burst;
#[path = "../examples/support/worker_capacity_host.rs"]
mod host;

use std::collections::{BTreeMap, BTreeSet};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::Context;
use std::time::Instant;

use burst::{ActivationFault, Scheduler, Source, bounded, bounds, configuration, emit, id, live, nanos, snapshot};
use futures_executor::block_on;
use futures_util::FutureExt;
use serde_json::json;
use trogonai_harness_acp::worker_handoff::WorkerError;
use trogonai_harness_acp::worker_scheduler::{CapacityKind, HintDisposition, SchedulerError};
use trogonai_harness_agent::portable_journal::{InputDisposition, JournalInput};
use trogonai_harness_host::handoff::{HandoffStore, Settlement};
use trogonai_harness_host::memory::{FixedClock, MemoryJournalStore};

fn pending(task: &mut std::pin::Pin<&mut impl Future>) {
    assert!(
        task.as_mut()
            .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
            .is_pending()
    );
}

async fn accepted(source: &Source) -> Vec<JournalInput> {
    source
        .inbox()
        .reconnect()
        .await
        .unwrap()
        .inputs()
        .iter()
        .map(|input| input.input.clone())
        .collect()
}

#[test]
fn sustained_mixed_size_bursts_bound_hints_and_serve_sparse_inputs_in_real_service_order() {
    block_on(async {
        let scenario = "sustained-mixed-size-burst";
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let mut sources = Vec::new();
        for identity in 40..44 {
            sources.push(Source::new(identity, clock.clone(), store.clone()).await);
        }
        let limits = bounds(4, 1, 48, 2);
        configuration(scenario, limits);
        let scheduler = Scheduler::new(limits);
        let scopes = sources
            .iter()
            .map(|source| {
                scheduler
                    .register(source.binding.clone(), store.clone(), source.clone())
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let sizes = [32, 256, 1024, 4096];
        let depths = [16, 2, 2, 2];
        emit(
            json!({"record":"workload","scenario":scenario,"initial_queue_depths":depths,
            "payload_bytes":sizes,"sustained_additional_noisy_inputs":4}),
        );
        let mut queued = BTreeMap::new();
        let mut hint_overload = 0;
        let mut ready_overload = 0;
        let mut admitted_hints = 0;
        for (index, source) in sources.iter().enumerate() {
            for sequence in 0..depths[index] {
                let input = id(index, sequence);
                source
                    .inbox()
                    .enqueue(input.clone(), &"x".repeat(sizes[index]), &[])
                    .await
                    .unwrap();
                queued.insert((index, input.as_str().to_owned()), (Instant::now(), sizes[index]));
                match scheduler.notify(&scopes[index], input).unwrap() {
                    HintDisposition::Queued => admitted_hints += 1,
                    HintDisposition::Deferred(CapacityKind::HintBytes) => hint_overload += 1,
                    HintDisposition::Deferred(CapacityKind::ReadyScopes) => ready_overload += 1,
                    other => panic!("unexpected initial disposition {other:?}"),
                }
                bounded(&scheduler, limits);
            }
        }
        assert!(hint_overload > 0);
        assert_eq!(ready_overload, 6);
        assert_eq!(
            scheduler.notify(&scopes[0], id(0, 0)).unwrap(),
            HintDisposition::Duplicate
        );
        assert_eq!(sources.iter().map(|source| source.activations.get()).sum::<usize>(), 0);
        assert_eq!(live(&sources), 0);
        snapshot(scenario, "burst-accepted", &scheduler, &store, &sources).await;
        let mut order = Vec::new();
        let mut serviced = BTreeSet::new();
        let mut added = 0;
        for ordinal in 0..26 {
            scheduler.rescan().await.unwrap();
            let worker = scheduler
                .next()
                .await
                .unwrap()
                .expect("finite accepted work remains ready");
            let index = sources
                .iter()
                .position(|source| &source.binding == worker.binding())
                .unwrap();
            let state = sources[index].inbox().reconnect().await.unwrap();
            assert!(state.open_turn().is_none());
            let selected = state.pending_inputs().next().unwrap().input.id.clone();
            let key = (index, selected.as_str().to_owned());
            let (queued_at, input_bytes) = queued[&key];
            assert!(serviced.insert(key));
            order.push(index);
            if index == 0 && added < 4 {
                let input = id(0, depths[0] + added);
                sources[0]
                    .inbox()
                    .enqueue(input.clone(), &"x".repeat(sizes[0]), &[])
                    .await
                    .unwrap();
                queued.insert((0, input.as_str().to_owned()), (Instant::now(), sizes[0]));
                match scheduler.notify(&scopes[0], input).unwrap() {
                    HintDisposition::Queued => admitted_hints += 1,
                    HintDisposition::Deferred(CapacityKind::HintBytes) => hint_overload += 1,
                    other => panic!("unexpected active noisy hint {other:?}"),
                }
                added += 1;
            }
            bounded(&scheduler, limits);
            let request_before = sources[index].model.requests.load(Ordering::SeqCst);
            let started = Instant::now();
            let queue_age = nanos(queued_at);
            assert_eq!(worker.run().await.unwrap(), Settlement::Completed);
            emit(
                json!({"record":"service","scenario":scenario,"ordinal":ordinal,"scope":index,
                "input":selected.as_str(),"input_bytes":input_bytes,"observed_queue_age_ns":queue_age,
                "run_settlement_ns":nanos(started),"provider_request_delta":sources[index].model.requests.load(Ordering::SeqCst)-request_before,
                "active_workers_after":scheduler.stats().active_workers,"live_provider_streams_after":live(&sources)}),
            );
            assert_eq!(scheduler.stats().active_workers, 0);
            assert_eq!(live(&sources), 0);
            bounded(&scheduler, limits);
        }
        assert_eq!(added, 4);
        assert_eq!(serviced.len(), queued.len());
        for index in 1..4 {
            let first = order.iter().position(|served| *served == index).unwrap();
            assert!(
                first < 8,
                "sparse scope {index} first service {first}, observed {order:?}"
            );
        }
        for source in &sources {
            let state = source.inbox().reconnect().await.unwrap();
            assert_eq!(state.pending_inputs().count(), 0);
            assert!(state.open_turn().is_none());
            assert!(
                state
                    .inputs()
                    .iter()
                    .all(|input| input.disposition == InputDisposition::Placed)
            );
        }
        scheduler.rescan().await.unwrap();
        assert!(scheduler.next().await.unwrap().is_none());
        assert_eq!(scheduler.stats().hint_bytes, 0);
        emit(
            json!({"record":"overload","scenario":scenario,"ready_deferrals":ready_overload,
            "hint_byte_deferrals":hint_overload,"admitted_hints":admitted_hints,"service_order":order}),
        );
        snapshot(scenario, "all-accepted-inputs-completed", &scheduler, &store, &sources).await;
    });
}

#[test]
fn deep_queued_cancel_drop_and_scheduler_restart_retain_all_inputs_and_release_live_permits() {
    block_on(async {
        let scenario = "deep-queue-cancel-drop-restart";
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let mut sources = Vec::new();
        for identity in 50..53 {
            sources.push(Source::new(identity, clock.clone(), store.clone()).await);
        }
        let limits = bounds(3, 2, 64, 2);
        configuration(scenario, limits);
        emit(
            json!({"record":"workload","scenario":scenario,"initial_queue_depths":[16,16,16],
            "payload_bytes":[32,256,1024],"held_provider_streams":2}),
        );
        let scheduler = Scheduler::new(limits);
        let mut scopes = Vec::new();
        let mut originals = Vec::new();
        for (index, source) in sources.iter().enumerate() {
            source.model.hold.store(true, Ordering::SeqCst);
            scopes.push(
                scheduler
                    .register(source.binding.clone(), store.clone(), source.clone())
                    .unwrap(),
            );
            for sequence in 0..16 {
                source
                    .inbox()
                    .enqueue(id(index, sequence), &"q".repeat([32, 256, 1024][index]), &[])
                    .await
                    .unwrap();
            }
            originals.push(accepted(source).await);
        }
        let initial_rescan = scheduler.rescan().await.unwrap();
        assert_eq!(initial_rescan.queued_scopes, 2);
        assert_eq!(initial_rescan.deferred_scopes, 1);
        emit(json!({"record":"rescan","scenario":scenario,
            "queued_scopes":initial_rescan.queued_scopes,"deferred_scopes":initial_rescan.deferred_scopes}));
        let first = scheduler.next().await.unwrap().unwrap();
        let first_index = sources
            .iter()
            .position(|source| source.binding == *first.binding())
            .unwrap();
        let mut first_task = Box::pin(first.run());
        pending(&mut first_task.as_mut());
        let second = scheduler.next().await.unwrap().unwrap();
        let second_index = sources
            .iter()
            .position(|source| source.binding == *second.binding())
            .unwrap();
        assert_ne!(first_index, second_index);
        let mut second_task = Box::pin(second.run());
        pending(&mut second_task.as_mut());
        scheduler.rescan().await.unwrap();
        assert_eq!(scheduler.stats().active_workers, 2);
        assert_eq!(live(&sources), 2);
        let active_deferrals = usize::from(matches!(
            scheduler.next().await,
            Err(SchedulerError::Capacity(CapacityKind::ActiveWorkers))
        ));
        assert_eq!(active_deferrals, 1);
        emit(json!({"record":"overload","scenario":scenario,
            "active_worker_deferrals":active_deferrals}));
        bounded(&scheduler, limits);
        snapshot(scenario, "two-held-provider-streams", &scheduler, &store, &sources).await;
        scheduler.stop(&scopes[first_index]).unwrap();
        assert_eq!(first_task.await.unwrap(), Settlement::EngineStopped);
        assert_eq!(scheduler.stats().active_workers, 1);
        assert_eq!(live(&sources), 1);
        drop(second_task);
        assert_eq!(scheduler.stats().active_workers, 0);
        assert_eq!(live(&sources), 0);
        for (source, original) in sources.iter().zip(&originals) {
            assert_eq!(&accepted(source).await, original);
            let state = source.inbox().reconnect().await.unwrap();
            assert_eq!(
                state.pending_inputs().count() + usize::from(state.open_turn().is_some()),
                16
            );
        }
        snapshot(scenario, "cancelled-and-dropped", &scheduler, &store, &sources).await;
        drop(scheduler);
        let restarted = Scheduler::new(limits);
        for source in &sources {
            source.model.hold.store(false, Ordering::SeqCst);
            restarted
                .register(source.binding.clone(), store.clone(), source.clone())
                .unwrap();
        }
        let mut completed = [0usize; 3];
        for ordinal in 0..48 {
            restarted.rescan().await.unwrap();
            let worker = restarted
                .next()
                .await
                .unwrap()
                .expect("restart rediscovers durable work without old hints");
            let index = sources
                .iter()
                .position(|source| source.binding == *worker.binding())
                .unwrap();
            let started = Instant::now();
            assert_eq!(worker.run().await.unwrap(), Settlement::Completed);
            completed[index] += 1;
            bounded(&restarted, limits);
            assert_eq!(restarted.stats().active_workers, 0);
            assert_eq!(live(&sources), 0);
            emit(json!({"record":"restart-service","scenario":scenario,"ordinal":ordinal,
                "scope":index,"run_settlement_ns":nanos(started)}));
        }
        assert_eq!(completed, [16, 16, 16]);
        for (source, original) in sources.iter().zip(&originals) {
            assert_eq!(&accepted(source).await, original);
            let state = source.inbox().reconnect().await.unwrap();
            assert_eq!(state.pending_inputs().count(), 0);
            assert!(state.open_turn().is_none());
            assert!(
                state
                    .inputs()
                    .iter()
                    .all(|input| input.disposition == InputDisposition::Placed)
            );
        }
        restarted.rescan().await.unwrap();
        assert!(restarted.next().await.unwrap().is_none());
        snapshot(
            scenario,
            "restart-completed-all-original-inputs",
            &restarted,
            &store,
            &sources,
        )
        .await;
    });
}

#[test]
fn activation_panics_admission_refusals_and_failed_claim_persistence_restore_exact_queued_work() {
    block_on(async {
        for fault in [
            ActivationFault::PanicBeforeClaim,
            ActivationFault::PanicAfterClaim,
            ActivationFault::Admission,
            ActivationFault::None,
        ] {
            let clock = Arc::new(FixedClock::new());
            let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
            let source = Source::new(60, clock, store.clone()).await;
            for sequence in 0..12 {
                source
                    .inbox()
                    .enqueue(id(0, sequence), "retained synthetic test prompt", &[])
                    .await
                    .unwrap();
            }
            let original = accepted(&source).await;
            let limits = bounds(1, 1, 16, 1);
            let scheduler = Scheduler::new(limits);
            let scope = scheduler
                .register(source.binding.clone(), store.clone(), source.clone())
                .unwrap();
            scheduler.notify(&scope, id(0, 0)).unwrap();
            source.fault.set(fault);
            if matches!(fault, ActivationFault::None) {
                store.fail_next_claim();
            }
            let result = AssertUnwindSafe(scheduler.next()).catch_unwind().await;
            match fault {
                ActivationFault::PanicBeforeClaim | ActivationFault::PanicAfterClaim => {
                    assert!(result.is_err())
                }
                ActivationFault::Admission => assert!(matches!(
                    result,
                    Ok(Err(SchedulerError::Worker(WorkerError::Admission(_))))
                )),
                ActivationFault::None => assert!(matches!(
                    result,
                    Ok(Err(SchedulerError::Worker(WorkerError::Handoff(_))))
                )),
            }
            assert_eq!(scheduler.stats().active_workers, 0);
            assert_eq!(scheduler.stats().ready_scopes, 1);
            assert_eq!(source.model.requests.load(Ordering::SeqCst), 0);
            assert_eq!(source.model.live_streams.load(Ordering::SeqCst), 0);
            assert_eq!(accepted(&source).await, original);
            assert_eq!(source.inbox().reconnect().await.unwrap().pending_inputs().count(), 12);
            let worker = scheduler.next().await.unwrap().unwrap();
            assert_eq!(worker.run().await.unwrap(), Settlement::Completed);
            assert_eq!(scheduler.stats().active_workers, 0);
            assert_eq!(source.inbox().reconnect().await.unwrap().pending_inputs().count(), 11);
            assert_eq!(accepted(&source).await, original);
            bounded(&scheduler, limits);
        }
    });
}

#[test]
fn a_lost_settlement_ack_releases_capacity_without_reexecuting_completed_work() {
    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let first = Source::new(70, clock.clone(), store.clone()).await;
        let second = Source::new(71, clock, store.clone()).await;
        let scheduler = Scheduler::new(bounds(2, 2, 64, 1));
        for (index, source) in [&first, &second].into_iter().enumerate() {
            source
                .inbox()
                .enqueue(id(index, 0), "finite settlement fault control", &[])
                .await
                .unwrap();
            scheduler
                .register(source.binding.clone(), store.clone(), source.clone())
                .unwrap();
        }
        scheduler.rescan().await.unwrap();
        let worker = scheduler.next().await.unwrap().unwrap();
        assert_eq!(worker.binding(), &first.binding);
        let claim = first.last_claim.borrow().clone().unwrap();
        store.fail_next_settlement_after_write();
        assert!(matches!(
            worker.run().await,
            Err(SchedulerError::Worker(WorkerError::Handoff(_)))
        ));
        assert_eq!(scheduler.stats().active_workers, 0);
        assert_eq!(store.settlement(&claim).await.unwrap(), Some(Settlement::Completed));
        assert_eq!(first.inbox().reconnect().await.unwrap().pending_inputs().count(), 0);
        let worker = scheduler.next().await.unwrap().unwrap();
        assert_eq!(worker.binding(), &second.binding);
        assert_eq!(worker.run().await.unwrap(), Settlement::Completed);
        scheduler.rescan().await.unwrap();
        assert!(scheduler.next().await.unwrap().is_none());
        assert_eq!(first.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(second.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(scheduler.stats().active_workers, 0);
        assert_eq!(scheduler.stats().hint_bytes, 0);
    });
}
