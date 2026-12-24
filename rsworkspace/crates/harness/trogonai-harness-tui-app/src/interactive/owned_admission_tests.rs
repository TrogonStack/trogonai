#[test]
fn a_turn_blocked_in_startup_io_cannot_acquire_the_replacement_publication_epoch() {
    with_native_writable_tool_result_runtime_and_faults(|runtime, faults| {
        give_runtime_a_credential(runtime);
        let called = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&called);
        let mut owned = Arc::try_unwrap(runtime.owned_turn_runtime()).ok().unwrap();
        owned.run_queued_prompt = Arc::new(move |_, live, _| {
            observed.store(true, Ordering::SeqCst);
            let _ = (live.write_output)("obsolete startup output");
            Ok(())
        });
        runtime.queue_prompt_text("queued before transition").unwrap();
        let gate = faults.hold_file_sync();
        let shutdown = Arc::clone(&runtime.worker_shutdown);
        let cv = Arc::clone(&runtime.worker_cv);
        let original = std::thread::spawn(move || owned.worker_loop());
        struct Cleanup {
            gate: trogonai_harness_host::private_state::memory::FileSyncGate,
            shutdown: Arc<AtomicBool>,
            cv: Arc<Condvar>,
            join: Option<JoinHandle<()>>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                self.shutdown.store(true, Ordering::SeqCst);
                self.cv.notify_all();
                self.gate.release();
                if let Some(join) = self.join.take() {
                    let _ = join.join();
                }
            }
        }
        let cleanup = Cleanup {
            gate: gate.clone(),
            shutdown,
            cv,
            join: Some(original),
        };
        draw_until(runtime, "the actual prompt-start commit reached file sync", || {
            gate.entered()
        });
        runtime.revoke_turn_publication();
        let replacement = CancelToken::new();
        *runtime.active_turn_cancel.lock().unwrap() = Some(replacement.clone());
        drop(cleanup);
        assert!(
            !called.load(Ordering::SeqCst),
            "old admitted turn cannot start with the replacement epoch"
        );
        assert!(Arc::ptr_eq(
            runtime.active_turn_cancel.lock().unwrap().as_ref().unwrap().as_flag(),
            replacement.as_flag()
        ));
    });
}

/// A turn worker whose prompt card the UI has not drawn yet.
struct UndrawnPromptWorker {
    replied: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    cv: Arc<Condvar>,
    join: Option<JoinHandle<()>>,
}

impl UndrawnPromptWorker {
    /// Queues a prompt and returns once its turn has either replied or held
    /// back for the card.
    fn start(runtime: &NativeAppRuntimeComposition<'_>) -> Self {
        give_runtime_a_credential(runtime);
        let replied = Arc::new(AtomicBool::new(false));
        let runner_replied = Arc::clone(&replied);
        let trace = Arc::new(trogonai_harness_host::trace::CapturingTraceSink::new());
        let mut owned = Arc::try_unwrap(runtime.owned_turn_runtime()).ok().unwrap();
        owned.tracer = Arc::new(Tracer::new(Arc::new(FixedClock::new())).with_sink(trace.clone()));
        owned.run_queued_prompt = Arc::new(move |_, live, _| {
            (live.write_output)("the reply").unwrap();
            runner_replied.store(true, Ordering::SeqCst);
            Ok(())
        });
        // Submitting while another turn is still ending queues the prompt
        // directly, so only the worker's event carries its card.
        runtime.queue_prompt_text("the prompt").unwrap();
        let started = Self {
            replied,
            shutdown: Arc::clone(&runtime.worker_shutdown),
            cv: Arc::clone(&runtime.worker_cv),
            join: Some(std::thread::spawn(move || owned.worker_loop())),
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !started.replied() && !trace.written().contains("waiting for the prompt card") {
            assert!(Instant::now() < deadline, "the worker took the prompt");
            std::thread::yield_now();
        }
        started
    }

    fn replied(&self) -> bool {
        self.replied.load(Ordering::SeqCst)
    }

    fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.cv.notify_all();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for UndrawnPromptWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[test]
fn a_reply_that_beats_the_next_ui_tick_still_lands_below_its_prompt() {
    with_native_writable_tool_result_runtime(|runtime| {
        let mut worker = UndrawnPromptWorker::start(runtime);
        draw_until(runtime, "the reply arrived", || worker.replied());
        worker.stop();

        let transcript = runtime.transcript.lock().unwrap();
        let position = |class: TranscriptEntryClass| {
            transcript
                .entries()
                .iter()
                .position(|entry| entry_class_for_entry(entry) == class)
                .unwrap_or_else(|| panic!("no {class:?} in {:?}", transcript.entries()))
        };
        let prompt = position(TranscriptEntryClass::UserTurn);
        let reply = position(TranscriptEntryClass::UnknownRaw);
        assert!(prompt < reply, "prompt at {prompt}, reply at {reply}");
    });
}

#[test]
fn a_session_switch_does_not_wait_for_a_prompt_card_it_will_never_draw() {
    with_native_writable_tool_result_runtime(|runtime| {
        let worker = UndrawnPromptWorker::start(runtime);
        runtime.revoke_turn_publication();

        let deadline = Instant::now() + Duration::from_secs(5);
        while runtime.worker.lock().unwrap().is_processing() {
            assert!(Instant::now() < deadline, "the worker went idle with the card undrawn");
            std::thread::yield_now();
        }
        assert!(runtime.worker.lock().unwrap().pending_event_count() > 0);
        assert!(!worker.replied(), "a turn of the replaced session ran");
    });
}

#[test]
fn a_worker_told_to_stop_before_the_prompt_card_is_drawn_does_not_run_the_turn() {
    with_native_writable_tool_result_runtime(|runtime| {
        let mut worker = UndrawnPromptWorker::start(runtime);
        worker.stop();
        assert!(!worker.replied(), "the turn ran during shutdown");
    });
}
