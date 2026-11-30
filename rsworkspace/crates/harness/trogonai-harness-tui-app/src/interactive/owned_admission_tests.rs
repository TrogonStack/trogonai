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
        runtime
            .queue_prompt_text("queued before transition")
            .unwrap();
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
        let deadline = Instant::now() + Duration::from_secs(2);
        while !gate.entered() {
            assert!(
                Instant::now() < deadline,
                "actual prompt-start commit reached file sync"
            );
            std::thread::yield_now();
        }
        runtime.revoke_turn_publication();
        let replacement = CancelToken::new();
        *runtime.active_turn_cancel.lock().unwrap() = Some(replacement.clone());
        drop(cleanup);
        assert!(
            !called.load(Ordering::SeqCst),
            "old admitted turn cannot start with the replacement epoch"
        );
        assert!(Arc::ptr_eq(
            runtime
                .active_turn_cancel
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .as_flag(),
            replacement.as_flag()
        ));
    });
}
