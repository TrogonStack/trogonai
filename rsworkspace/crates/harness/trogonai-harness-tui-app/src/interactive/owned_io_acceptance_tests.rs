#[test]
fn shutdown_does_not_wait_for_an_admitted_durable_queue_save() {
    with_native_writable_tool_result_runtime_and_faults(|runtime, faults| {
        give_runtime_a_credential(runtime);
        let (entered_tx, entered_rx) = mpsc::channel();
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let runner_release = Arc::clone(&release);
        let mut owned = Arc::try_unwrap(runtime.owned_turn_runtime()).ok().expect("fresh owner");
        owned.run_queued_prompt = Arc::new(move |_, _, _| {
            entered_tx.send(()).unwrap();
            let (lock, cv) = &*runner_release;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = cv.wait(released).unwrap();
            }
            Ok(())
        });
        let owned = Arc::new(owned);
        let original = std::thread::spawn(move || owned.worker_loop());
        let (joined_tx, joined_rx) = mpsc::channel();
        *runtime.worker_join.lock().unwrap() = Some(std::thread::spawn(move || {
            let _ = joined_tx.send(original.join().is_ok());
        }));
        runtime.worker_started.store(true, Ordering::SeqCst);
        struct Cleanup {
            release: Arc<(Mutex<bool>, Condvar)>,
            gate: Option<trogonai_harness_host::private_state::memory::FileSyncGate>,
            shutdown: Arc<AtomicBool>,
            cv: Arc<Condvar>,
            joined: mpsc::Receiver<bool>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let (lock, cv) = &*self.release;
                *lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
                cv.notify_all();
                self.shutdown.store(true, Ordering::SeqCst);
                self.cv.notify_all();
                if let Some(gate) = &self.gate {
                    gate.release();
                }
                let _ = self.joined.recv();
            }
        }
        let mut cleanup = Cleanup {
            release: Arc::clone(&release),
            gate: None,
            shutdown: Arc::clone(&runtime.worker_shutdown),
            cv: Arc::clone(&runtime.worker_cv),
            joined: joined_rx,
        };
        runtime.queue_prompt_text("durable held save").unwrap();
        draw_until(runtime, "the runner entered", || entered_rx.try_recv().is_ok());
        let gate = faults.hold_file_sync();
        cleanup.gate = Some(gate.clone());
        {
            let (lock, cv) = &*release;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while !gate.entered() {
            assert!(Instant::now() < deadline, "actual durable save reached file sync");
            std::thread::yield_now();
        }
        let started = Instant::now();
        AppRuntimeComposition::shutdown(runtime, false);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(
            runtime.durable_queue.try_lock().is_err(),
            "original commit still owns its real queue"
        );
        drop(cleanup);
        assert_eq!(
            runtime.readback_saved_queue().unwrap(),
            vec![("durable held save".to_owned(), true)],
            "reopened queue has exactly the confirmed interrupted record"
        );
    });
}

#[test]
fn completion_clears_only_its_own_cancel_token() {
    with_native_writable_tool_result_runtime(|runtime| {
        let owned = runtime.owned_turn_runtime();
        let old = CancelToken::new();
        let replacement = CancelToken::new();
        *runtime.active_turn_cancel.lock().unwrap() = Some(replacement.clone());
        owned.clear_completed_cancel(&old);
        assert!(Arc::ptr_eq(
            runtime.active_turn_cancel.lock().unwrap().as_ref().unwrap().as_flag(),
            replacement.as_flag()
        ));
        owned.clear_completed_cancel(&replacement);
        assert!(runtime.active_turn_cancel.lock().unwrap().is_none());
    });
}

fn exercise_cancelled_shutdown_completion(
    replace_epoch: bool,
    terminal_outcome: Option<trogonai_harness_types::TurnPresentationOutcome>,
) {
    with_native_writable_tool_result_runtime(|runtime| {
        give_runtime_a_credential(runtime);
        let (entered_tx, entered_rx) = mpsc::channel();
        let rejected = Arc::new(AtomicBool::new(false));
        let observed_rejected = Arc::clone(&rejected);
        let mut owned = Arc::try_unwrap(runtime.owned_turn_runtime()).ok().unwrap();
        owned.run_queued_prompt = Arc::new(move |prompt, live, _| {
            entered_tx.send(()).unwrap();
            block_on(live.cancel.cancelled());
            let mut finished = FinishedPrompt::new(HistoryTurn::Interrupted(Box::new(
                trogonai_harness_types::InterruptedHistoryTurn::cancelled(trogonai_harness_types::UserTurn::new(
                    &prompt.prompt,
                )),
            )));
            finished.terminal_outcome = terminal_outcome;
            observed_rejected.store((live.publish_finished_prompt)(finished).is_err(), Ordering::SeqCst);
            Ok(())
        });
        let original = std::thread::spawn(move || owned.worker_loop());
        let (joined_tx, joined_rx) = mpsc::channel();
        *runtime.worker_join.lock().unwrap() = Some(std::thread::spawn(move || {
            let _ = joined_tx.send(original.join().is_ok());
        }));
        runtime.worker_started.store(true, Ordering::SeqCst);
        struct Cleanup {
            cancel: Arc<Mutex<Option<CancelToken>>>,
            shutdown: Arc<AtomicBool>,
            cv: Arc<Condvar>,
            joined: mpsc::Receiver<bool>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(cancel) = self
                    .cancel
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                {
                    cancel.cancel();
                }
                self.shutdown.store(true, Ordering::SeqCst);
                self.cv.notify_all();
                let _ = self.joined.recv_timeout(Duration::from_secs(5));
            }
        }
        let cleanup = Cleanup {
            cancel: Arc::clone(&runtime.active_turn_cancel),
            shutdown: Arc::clone(&runtime.worker_shutdown),
            cv: Arc::clone(&runtime.worker_cv),
            joined: joined_rx,
        };
        runtime.queue_prompt_text("cancelled during shutdown").unwrap();
        draw_until(runtime, "the runner entered", || entered_rx.try_recv().is_ok());
        if replace_epoch {
            runtime.revoke_turn_publication();
        }
        AppRuntimeComposition::shutdown(runtime, false);
        drop(cleanup);
        assert!(
            rejected.load(Ordering::SeqCst),
            "revoked UI publication remains refused"
        );
        let persistence = runtime.session_persistence.lock().unwrap();
        let turns = persisted_turns(persistence.writable().unwrap());
        assert_eq!(
            turns.len(),
            usize::from(
                !replace_epoch
                    && terminal_outcome == Some(trogonai_harness_types::TurnPresentationOutcome::Interrupted)
            ),
            "only the original admitted shutdown completion is durable"
        );
        if !replace_epoch && terminal_outcome.is_some() {
            assert!(matches!(turns[0], HistoryTurn::Interrupted(_)));
        }
        assert!(runtime.pending_finished_prompt.lock().unwrap().is_none());
    });
}

#[test]
fn shutdown_records_the_active_turn_after_revoking_ui_publication() {
    exercise_cancelled_shutdown_completion(
        false,
        Some(trogonai_harness_types::TurnPresentationOutcome::Interrupted),
    );
}

#[test]
fn shutdown_does_not_record_a_completion_from_a_replaced_publication_epoch() {
    exercise_cancelled_shutdown_completion(true, Some(trogonai_harness_types::TurnPresentationOutcome::Interrupted));
}

#[test]
fn shutdown_does_not_record_an_unfinalized_late_completion() {
    exercise_cancelled_shutdown_completion(false, None);
}

#[test]
fn a_retained_completion_callback_is_closed_when_the_actual_runner_returns() {
    with_native_writable_tool_result_runtime(|runtime| {
        give_runtime_a_credential(runtime);
        let (callback_tx, callback_rx) = mpsc::channel();
        let mut owned = Arc::try_unwrap(runtime.owned_turn_runtime()).ok().unwrap();
        owned.run_queued_prompt = Arc::new(move |_, live, _| {
            callback_tx
                .send(live.publish_finished_prompt)
                .unwrap_or_else(|_| panic!("callback observer stays live"));
            Ok(())
        });
        runtime.queue_prompt_text("returns without publishing").unwrap();
        let prompt = runtime
            .worker
            .lock()
            .unwrap()
            .try_take_next_prompt(&runtime.tracer)
            .unwrap();
        owned.process_queued_prompt_sync(prompt).unwrap();
        let callback = callback_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let finished = FinishedPrompt::new(HistoryTurn::Interrupted(Box::new(
            trogonai_harness_types::InterruptedHistoryTurn::cancelled(trogonai_harness_types::UserTurn::new(
                "late callback",
            )),
        )));
        assert!(
            callback(finished).is_err(),
            "actual runner return seals the retained callback"
        );
        assert!(runtime.pending_finished_prompt.lock().unwrap().is_none());
    });
}

#[test]
fn shutdown_reports_a_failed_durable_completion_acknowledgment() {
    with_native_writable_tool_result_runtime_and_faults(|runtime, faults| {
        give_runtime_a_credential(runtime);
        let (entered_tx, entered_rx) = mpsc::channel();
        let rejected = Arc::new(AtomicBool::new(false));
        let observed_rejected = Arc::clone(&rejected);
        let mut owned = Arc::try_unwrap(runtime.owned_turn_runtime()).ok().unwrap();
        owned.run_queued_prompt = Arc::new(move |prompt, live, _| {
            entered_tx.send(()).unwrap();
            block_on(live.cancel.cancelled());
            let mut finished = FinishedPrompt::new(HistoryTurn::Interrupted(Box::new(
                trogonai_harness_types::InterruptedHistoryTurn::cancelled(trogonai_harness_types::UserTurn::new(
                    &prompt.prompt,
                )),
            )));
            finished.terminal_outcome = Some(trogonai_harness_types::TurnPresentationOutcome::Interrupted);
            observed_rejected.store((live.publish_finished_prompt)(finished).is_err(), Ordering::SeqCst);
            Ok(())
        });
        let original = std::thread::spawn(move || owned.worker_loop());
        let (joined_tx, joined_rx) = mpsc::channel();
        *runtime.worker_join.lock().unwrap() = Some(std::thread::spawn(move || {
            let _ = joined_tx.send(original.join().is_ok());
        }));
        runtime.worker_started.store(true, Ordering::SeqCst);
        struct Cleanup {
            cancel: Arc<Mutex<Option<CancelToken>>>,
            shutdown: Arc<AtomicBool>,
            cv: Arc<Condvar>,
            joined: mpsc::Receiver<bool>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(cancel) = self
                    .cancel
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                {
                    cancel.cancel();
                }
                self.shutdown.store(true, Ordering::SeqCst);
                self.cv.notify_all();
                let _ = self.joined.recv_timeout(Duration::from_secs(5));
            }
        }
        let cleanup = Cleanup {
            cancel: Arc::clone(&runtime.active_turn_cancel),
            shutdown: Arc::clone(&runtime.worker_shutdown),
            cv: Arc::clone(&runtime.worker_cv),
            joined: joined_rx,
        };
        runtime
            .queue_prompt_text("cancel with failed queue acknowledgment")
            .unwrap();
        draw_until(runtime, "the runner entered", || entered_rx.try_recv().is_ok());
        faults.fail_writes_on_payload(b"\"records\":[]");
        AppRuntimeComposition::shutdown(runtime, false);
        drop(cleanup);
        assert!(rejected.load(Ordering::SeqCst), "UI publication remains revoked");
        assert!(
            faults.refused_writes() > 0,
            "the real empty-queue acknowledgment reached storage"
        );
        assert_eq!(
            runtime
                .session_persistence
                .lock()
                .unwrap()
                .writable()
                .map(persisted_turns)
                .unwrap()
                .len(),
            1,
            "history committed before its queue acknowledgment failed"
        );
        let failure = AppRuntimeComposition::take_shutdown_failure(runtime)
            .expect("failed durable acknowledgment must survive revoked UI publication");
        assert!(failure.contains("turn queue was not durably confirmed"));
    });
}

#[test]
fn shutdown_clears_a_direct_command_no_longer_in_the_worker_queue() {
    with_native_writable_tool_result_runtime(|runtime| {
        give_runtime_a_credential(runtime);
        AppRuntimeComposition::submit_direct_terminal(runtime, "printf 'unowned direct'")
            .expect("the direct command is admitted");
        let taken = runtime
            .worker
            .lock()
            .unwrap()
            .try_take_next_prompt(&runtime.tracer)
            .expect("the worker queue holds the direct command");
        assert!(
            !runtime.direct_commands.lock().unwrap().is_empty(),
            "the accepted direct command is registered before shutdown"
        );
        AppRuntimeComposition::shutdown(runtime, false);
        assert!(
            runtime.direct_commands.lock().unwrap().is_empty(),
            "shutdown leaves no accepted direct command registered, even after it left the queue"
        );
        drop(taken);
        assert_eq!(
            runtime.readback_saved_queue().unwrap(),
            vec![("!printf 'unowned direct'".to_owned(), true)],
            "the saved queue reports the direct command as interrupted, not run"
        );
    });
}

#[test]
fn shutdown_forgets_a_direct_command_the_worker_had_taken_from_the_queue() {
    with_native_writable_tool_result_runtime(|runtime| {
        give_runtime_a_credential(runtime);
        let mut owned = Arc::try_unwrap(runtime.owned_turn_runtime()).ok().expect("fresh owner");
        let runner_reached = Arc::new(AtomicBool::new(false));
        let observed_runner = Arc::clone(&runner_reached);
        owned.run_queued_prompt = Arc::new(move |_, _, _| {
            observed_runner.store(true, Ordering::SeqCst);
            Ok(())
        });
        let owned = Arc::new(owned);
        let original = std::thread::spawn(move || owned.worker_loop());
        let (joined_tx, joined_rx) = mpsc::channel();
        *runtime.worker_join.lock().unwrap() = Some(std::thread::spawn(move || {
            let _ = joined_tx.send(original.join().is_ok());
        }));
        runtime.worker_started.store(true, Ordering::SeqCst);
        struct Cleanup {
            cancel: Arc<Mutex<Option<CancelToken>>>,
            shutdown: Arc<AtomicBool>,
            cv: Arc<Condvar>,
            joined: mpsc::Receiver<bool>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(cancel) = self
                    .cancel
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                {
                    cancel.cancel();
                }
                self.shutdown.store(true, Ordering::SeqCst);
                self.cv.notify_all();
                let _ = self.joined.recv_timeout(Duration::from_secs(5));
            }
        }
        let cleanup = Cleanup {
            cancel: Arc::clone(&runtime.active_turn_cancel),
            shutdown: Arc::clone(&runtime.worker_shutdown),
            cv: Arc::clone(&runtime.worker_cv),
            joined: joined_rx,
        };
        AppRuntimeComposition::submit_direct_terminal(runtime, "printf 'taken direct'")
            .expect("the direct command is admitted");
        // The worker takes the prompt off the queue and waits for its prompt
        // card to be drawn. Nothing draws it here, so the taken prompt sits
        // between the queue take and the runner until shutdown wakes it.
        let deadline = Instant::now() + Duration::from_secs(5);
        while runtime.worker.lock().unwrap().active_turn_id().is_none() {
            assert!(
                Instant::now() < deadline,
                "the worker takes the direct command off the queue"
            );
            std::thread::yield_now();
        }
        AppRuntimeComposition::shutdown(runtime, false);
        drop(cleanup);
        assert!(
            !runner_reached.load(Ordering::SeqCst),
            "the worker stops before running the taken direct command"
        );
        assert!(
            runtime.direct_commands.lock().unwrap().is_empty(),
            "shutdown leaves no accepted direct command registered"
        );
        assert_eq!(
            runtime.readback_saved_queue().unwrap(),
            vec![("!printf 'taken direct'".to_owned(), true)],
            "the saved queue reports the direct command as interrupted, not run"
        );
    });
}
