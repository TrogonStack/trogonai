use super::*;

#[derive(Clone, Copy)]
struct NativePromptAuthority {
    generation: u64,
    turn: Option<trogonai_harness_types::TurnId>,
}

#[derive(Default)]
struct WorkerCompletionState {
    closed: bool,
    accepted: bool,
    rejected: Option<FinishedPrompt>,
}

struct WorkerCompletionCapture(Arc<Mutex<WorkerCompletionState>>);

impl WorkerCompletionCapture {
    fn wrap(
        publish: trogonai_harness_cli::ask::run::PublishFinishedPromptFn,
    ) -> (Self, trogonai_harness_cli::ask::run::PublishFinishedPromptFn) {
        let state = Arc::new(Mutex::new(WorkerCompletionState::default()));
        let captured = Arc::clone(&state);
        let wrapped = Arc::new(move |finished: FinishedPrompt| {
            // The original callback only takes memory locks. Serialize its
            // acceptance with sealing so a successful receipt is never replayed.
            let mut state = captured.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.closed {
                return Err("turn execution has returned".into());
            }
            let result = publish(finished.clone());
            if result.is_ok() {
                state.accepted = true;
                state.rejected = None;
            } else if !state.accepted && state.rejected.is_none() {
                state.rejected = Some(finished);
            }
            result
        });
        (Self(state), wrapped)
    }

    fn seal(&self) -> Option<FinishedPrompt> {
        let mut state = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.closed = true;
        state.rejected.take()
    }
}

impl Drop for WorkerCompletionCapture {
    fn drop(&mut self) {
        drop(self.seal());
    }
}

pub(super) struct NativeTurnRuntime {
    pub(super) program_status: Arc<Mutex<program_status::Reporter>>,
    pub(super) clock_handle: Arc<dyn Clock>,
    pub(super) timer: Arc<dyn Timer>,
    pub(super) cancel: CancelToken,
    pub(super) entropy: Arc<dyn Entropy>,
    pub(super) environment: Arc<dyn Environment>,
    pub(super) workspace_root: PathBuf,
    pub(super) login_shell: Option<PathBuf>,
    pub(super) session: Arc<Mutex<SessionRuntime>>,
    pub(super) session_persistence: Arc<std::sync::Mutex<SessionPersistence>>,
    pub(super) session_store: trogonai_harness_session::store::SessionStore,
    pub(super) writable: Arc<Mutex<Option<trogonai_harness_session::NativeWritableSession>>>,
    pub(super) change_tracker: Arc<futures_util::lock::Mutex<trogonai_harness_workspace::ChangeTracker>>,
    pub(super) transcript: Arc<std::sync::Mutex<TranscriptRuntime>>,
    pub(super) mcp: Arc<Mutex<Option<McpRuntime>>>,
    pub(super) mcp_availability: Arc<Mutex<trogonai_harness_mcp::model_catalog::AvailabilityBaseline>>,
    pub(super) worker: Arc<Mutex<WorkerRuntime>>,
    pub(super) diagnostics: Arc<SessionTraceJournal>,
    pub(super) durable_queue: Arc<Mutex<native_turn_queue::NativeTurnQueue>>,
    pub(super) worker_cv: Arc<Condvar>,
    pub(super) worker_shutdown: Arc<AtomicBool>,
    pub(super) pending_finished_prompt: Arc<Mutex<Option<FinishedPrompt>>>,
    pub(super) direct_commands: Arc<
        Mutex<std::collections::HashMap<trogonai_harness_types::TurnId, trogonai_harness_terminal::text::CommandText>>,
    >,
    pub(super) active_turn_cancel: Arc<Mutex<Option<CancelToken>>>,
    pub(super) stream: Arc<Mutex<StreamState>>,
    pub(super) submission: Arc<Mutex<SubmissionState>>,
    pub(super) tracer: Arc<Tracer>,
    pub(super) lifecycle_events: Arc<std::sync::Mutex<Vec<&'static str>>>,
    pub(super) processed_prompts: Arc<std::sync::Mutex<Vec<String>>>,
    pub(super) managed_executions: Arc<trogonai_harness_tooling::managed_execution::Runtime>,
    pub(super) model_cache: Arc<std::sync::Mutex<trogonai_harness_agent::model_cache_runtime::ModelCacheRuntime>>,
    pub(super) startup: Arc<Mutex<Option<Arc<StartupState>>>>,
    pub(super) run_queued_prompt: QueuedPromptRunner,
    pub(super) publication: Arc<Mutex<bool>>,
    pub(super) publication_generation: Arc<std::sync::atomic::AtomicU64>,
    pub(super) mcp_leases: Arc<trogonai_harness_cli::ask::mcp_seams::McpLeases>,
}

impl NativeTurnRuntime {
    pub(super) fn clear_completed_cancel(&self, completed: &CancelToken) {
        let mut active = self
            .active_turn_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if active
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current.as_flag(), completed.as_flag()))
        {
            *active = None;
        }
    }

    pub(super) fn startup(&self) -> Option<Arc<StartupState>> {
        self.startup
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(super) fn record_lifecycle(&self, event: &'static str) {
        self.lifecycle_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(event);
    }

    pub(super) fn park_turn_writable(&self) {
        let mut slot = self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(writable) = slot.take() else {
            return;
        };
        let mut persistence = self
            .session_persistence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if persistence.writable().is_none() {
            persistence.replace_writable(Some(writable));
            return;
        }
        *slot = Some(writable);
    }

    pub(super) fn publish_parked_finished_prompt_for_turn(
        &self,
        turn_id: Option<trogonai_harness_types::TurnId>,
    ) -> Result<bool, String> {
        self.publish_parked_finished_prompt_at(turn_id, self.publication_generation.load(Ordering::SeqCst))
    }

    fn publish_parked_finished_prompt_at(
        &self,
        turn_id: Option<trogonai_harness_types::TurnId>,
        generation: u64,
    ) -> Result<bool, String> {
        let gate = self.publication.lock().map_err(|_| "publication lock poisoned")?;
        if *gate || self.publication_generation.load(Ordering::SeqCst) != generation {
            return Ok(false);
        }
        let Some(mut finished) = self
            .pending_finished_prompt
            .lock()
            .map_err(|_| "finished prompt lock poisoned".to_owned())?
            .take()
        else {
            return Ok(false);
        };
        finished.queued_turn_id = turn_id;
        self.worker
            .lock()
            .map_err(|_| "worker runtime lock poisoned".to_owned())?
            .push_event(WorkerEvent::FinishPrompt(Box::new(finished)));
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .render_requests
            .request(Reason::Transcript);
        Ok(true)
    }

    #[cfg(test)]
    pub(super) fn live_turn_state(&self) -> trogonai_harness_cli::ask::run::LiveTurnState {
        let authority = NativePromptAuthority {
            generation: self.publication_generation.load(Ordering::SeqCst),
            turn: self
                .worker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active_turn_id(),
        };
        self.live_turn_state_for(authority)
            .expect("live state requires current publication authority")
    }

    fn live_turn_state_for(
        &self,
        authority: NativePromptAuthority,
    ) -> Option<trogonai_harness_cli::ask::run::LiveTurnState> {
        let publication = self
            .publication
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *publication || self.publication_generation.load(Ordering::SeqCst) != authority.generation {
            return None;
        }
        if self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_turn_id()
            != authority.turn
        {
            return None;
        }
        let transcript = Arc::clone(&self.transcript);
        let signals = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .signals();
        let cancel = CancelToken::new();
        *self
            .active_turn_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(cancel.clone());
        let wake_transcript = Arc::clone(&self.transcript);

        let publication = Arc::clone(&self.publication);
        let finish_publication = Arc::clone(&self.publication);
        let producing_turn = authority.turn;
        let restore_worker = Arc::clone(&self.worker);
        let output_worker = Arc::clone(&self.worker);
        let finish_worker = Arc::clone(&self.worker);
        let wake_worker = Arc::clone(&self.worker);
        let pending = Arc::clone(&self.pending_finished_prompt);
        let generation = authority.generation;
        let output_generation = Arc::clone(&self.publication_generation);
        let wake_generation = Arc::clone(&self.publication_generation);
        let restore_generation = Arc::clone(&self.publication_generation);
        let finish_generation = Arc::clone(&self.publication_generation);
        let output_publication = Arc::clone(&self.publication);
        let wake_publication = Arc::clone(&self.publication);
        Some(trogonai_harness_cli::ask::run::LiveTurnState {
            capabilities: self.model_cache.lock().ok().map(|cache| cache.request_capabilities()),
            store: self.session_store.clone(),
            writable: Arc::clone(&self.writable),
            session: Arc::clone(&self.session),
            change_tracker: trogonai_harness_cli::ask::run::TurnChangeTracker::new(
                Arc::clone(&self.change_tracker),
                Arc::clone(&self.publication_generation),
                generation,
            ),
            mcp: Arc::clone(&self.mcp),
            mcp_leases: Arc::clone(&self.mcp_leases),
            mcp_availability: Arc::clone(&self.mcp_availability),
            transcript: Arc::new(FullDetailSink(Arc::clone(&self.transcript)))
                as Arc<dyn trogonai_harness_cli::ask::run::FullDetailTranscript>,
            write_output: Arc::new(move |text| {
                let gate = output_publication
                    .lock()
                    .map_err(|_| io::Error::other("publication lock poisoned"))?;
                if *gate || output_generation.load(Ordering::SeqCst) != generation {
                    return Err(io::Error::other("turn publication revoked"));
                }
                let worker = output_worker
                    .lock()
                    .map_err(|_| io::Error::other("worker runtime lock poisoned"))?;
                if worker.active_turn_id() != producing_turn {
                    return Err(io::Error::other("turn publication revoked"));
                }
                transcript
                    .lock()
                    .map_err(|_| io::Error::other("transcript runtime lock poisoned"))?
                    .append_streaming_transcript(text.as_bytes());
                Ok(())
            }),
            signals,
            cancel,
            tracer: Arc::clone(&self.tracer),
            permission_worker: Arc::clone(&self.worker),
            network_journal: Arc::clone(&self.diagnostics)
                as Arc<dyn trogonai_harness_agent::gateway_step::NetworkJournal>,
            journal: Arc::clone(&self.diagnostics) as Arc<dyn ToolCallJournal>,
            catalog_journal: Arc::clone(&self.diagnostics) as Arc<dyn trogonai_harness_gateway::ModelCatalogJournal>,
            wake_ui: Arc::new(move || {
                let gate = wake_publication
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *gate || wake_generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                let worker = wake_worker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if worker.active_turn_id() != producing_turn {
                    return;
                }
                if let Ok(mut transcript) = wake_transcript.lock() {
                    transcript.render_requests.request(Reason::Modal);
                    transcript.render_requests.request(Reason::Footer);
                }
            }),
            managed_executions: Arc::clone(&self.managed_executions),
            restore_composer_if_empty: Some(Arc::new(move |prompt| {
                let _gate = publication.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if *_gate || restore_generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                let mut worker = restore_worker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if worker.active_turn_id() != producing_turn {
                    return;
                }
                worker.push_event(WorkerEvent::RestoreFailedPrompt(prompt.to_owned()));
            })),
            publish_finished_prompt: Arc::new(move |mut finished| {
                let gate = finish_publication.lock().map_err(|_| "publication lock poisoned")?;
                if *gate || finish_generation.load(Ordering::SeqCst) != generation {
                    return Err("turn publication revoked".into());
                }
                let worker = finish_worker.lock().map_err(|_| "worker runtime lock poisoned")?;
                if worker.active_turn_id() != producing_turn {
                    return Err("turn publication revoked".into());
                }
                finished.queued_turn_id = producing_turn;
                *pending.lock().map_err(|_| "finished prompt lock poisoned")? = Some(finished);
                Ok(())
            }),
        })
    }

    pub(super) fn end_turn_activity(&self) {
        {
            let mut stream = self.stream.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *stream = StreamState::default();
        }
        if let Ok(mut transcript) = self.transcript.lock() {
            transcript.render_requests.request(Reason::Footer);
        }
    }

    /// Takes a direct command's registration as soon as the worker owns its
    /// prompt, so a prompt the worker takes off the queue is never left
    /// registered when it stops before running it.
    fn take_direct_command(
        &self,
        turn_id: trogonai_harness_types::TurnId,
    ) -> Option<trogonai_harness_terminal::text::CommandText> {
        self.direct_commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&turn_id)
    }

    pub(super) fn process_queued_prompt_sync(&self, prompt: QueuedPrompt) -> Result<(), String> {
        let direct = self.take_direct_command(prompt.turn_id);
        let generation = self.take_admitted_prompt_epoch(prompt.turn_id)?;
        let authority = NativePromptAuthority {
            generation,
            turn: Some(prompt.turn_id),
        };
        self.process_queued_prompt_with_authority(prompt, authority, direct)
    }

    /// Writes down the model, provider, effort and fast mode a turn runs
    /// under, where they differ from what the session records.
    ///
    /// A choice made with `/model` or `/effort` takes effect at the next turn,
    /// so it is written there: what the session records is then what its turns
    /// actually ran under, and resuming it brings that back. Nothing is
    /// written when nothing changed, and a failed write never stops the turn;
    /// the session then records what it recorded before.
    pub(super) fn record_turn_preferences(&self, prompt: &QueuedPrompt) {
        let Ok(mut slot) = self.writable.lock() else {
            return;
        };
        let Some(writable) = slot.as_mut() else {
            return;
        };
        let recorded = &writable.state().preferences;
        let provider = self.startup().map(|startup| startup.active_provider);
        let change = trogonai_harness_session::PreferencesChanged {
            model: (recorded.model != prompt.route.model).then(|| prompt.route.model.clone()),
            effort: (recorded.effort != prompt.agent_settings.effort).then(|| prompt.agent_settings.effort.clone()),
            fast_mode: (recorded.fast_mode != prompt.agent_settings.fast_mode)
                .then_some(prompt.agent_settings.fast_mode),
            service_tier: None,
            // Only a session that already records a provider is told of a new
            // one: one that records none was not started here, and naming a
            // provider moves it to a format older readers refuse.
            provider: provider
                .filter(|provider| {
                    recorded
                        .provider
                        .as_deref()
                        .is_some_and(|recorded| !recorded.same_authority(*provider))
                })
                .map(Box::new),
        };
        if change == trogonai_harness_session::PreferencesChanged::default() {
            return;
        }
        let Some(now) = UnixMillis::from_system_time(self.clock_handle.now()) else {
            return;
        };
        let host = SessionHost {
            clock: &self.clock_handle,
            timer: self.timer.as_ref(),
            entropy: self.entropy.as_ref(),
            cancel: &self.cancel,
            tracer: &self.tracer,
        };
        if let Err(error) =
            block_on(writable.append_event(trogonai_harness_session::Event::PreferencesChanged(change), now, &host))
        {
            trace_log!(self.tracer, "session", "turn preferences not recorded err={error}");
        }
    }

    fn process_queued_prompt_with_authority(
        &self,
        prompt: QueuedPrompt,
        authority: NativePromptAuthority,
        direct: Option<trogonai_harness_terminal::text::CommandText>,
    ) -> Result<(), String> {
        let generation = authority.generation;
        {
            let mut slot = self.writable.lock().map_err(|_| "writable session lock poisoned")?;
            let mut persistence = self
                .session_persistence
                .lock()
                .map_err(|_| "session persistence lock poisoned")?;
            let gate = self.publication.lock().map_err(|_| "publication lock poisoned")?;
            if *gate || self.publication_generation.load(Ordering::SeqCst) != generation {
                return Err("queued input belongs to a different session publication epoch".into());
            }
            if slot.is_none() {
                *slot = persistence.replace_writable(None);
            }
        }
        self.durable_prompt_started_at(prompt.turn_id, generation)?;
        self.record_turn_preferences(&prompt);
        let Some(mut live) = self.live_turn_state_for(authority) else {
            return Ok(());
        };
        let original_owner = self.accepted_completion_owner(prompt.turn_id)?;
        let (completion, publish) = WorkerCompletionCapture::wrap(live.publish_finished_prompt);
        live.publish_finished_prompt = publish;
        let completed_cancel = live.cancel.clone();
        let direct_command = direct.is_some();
        let result = match direct {
            Some(command) => block_on(owned_direct_command::run_direct_command(self, command, &live.cancel)),
            None => {
                let Some(startup) = self.startup() else {
                    return Err("startup state unavailable".to_owned());
                };
                (self.run_queued_prompt)(&prompt, live, startup)
            }
        };
        let rejected = completion.seal();
        self.clear_completed_cancel(&completed_cancel);
        if let Some(mut finished) = rejected {
            let shutting_down = {
                let gate = self.publication.lock().map_err(|_| "publication lock poisoned")?;
                *gate && self.publication_generation.load(Ordering::SeqCst) == generation
            };
            let cancelled = completed_cancel.is_cancelled()
                && finished.terminal_outcome == Some(trogonai_harness_types::TurnPresentationOutcome::Interrupted)
                && matches!(&finished.turn, HistoryTurn::Interrupted(turn)
                    if turn.terminal_reason == trogonai_harness_types::history::InterruptedTerminalReason::Cancelled);
            if shutting_down && cancelled {
                finished.queued_turn_id = Some(prompt.turn_id);
                self.park_turn_writable();
                self.settle_completion_with_owner(finished, original_owner, Some(authority))?;
            }
        }
        {
            let mut slot = self.writable.lock().map_err(|_| "writable session lock poisoned")?;
            let mut persistence = self
                .session_persistence
                .lock()
                .map_err(|_| "session persistence lock poisoned")?;
            let gate = self.publication.lock().map_err(|_| "publication lock poisoned")?;
            if *gate || self.publication_generation.load(Ordering::SeqCst) != generation {
                return Ok(());
            }
            if persistence.writable().is_none() {
                persistence.replace_writable(slot.take());
            }
        }
        let published = self.publish_parked_finished_prompt_at(Some(prompt.turn_id), generation)?;
        if !published {
            self.durable_prompt_finished_at(prompt.turn_id, direct_command && result.is_ok(), generation)?;
        }
        result?;
        let gate = self.publication.lock().map_err(|_| "publication lock poisoned")?;
        if *gate || self.publication_generation.load(Ordering::SeqCst) != generation {
            return Ok(());
        }
        self.processed_prompts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(prompt.prompt.clone());
        self.record_lifecycle("process_queued_prompt");
        Ok(())
    }

    pub(super) fn accept_pending_presented_prompt(&self, turn_id: trogonai_harness_types::TurnId, generation: u64) {
        let gate = self
            .publication
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *gate || self.publication_generation.load(Ordering::SeqCst) != generation {
            return;
        }
        let Ok(mut submission) = self.submission.lock() else {
            return;
        };
        if submission.pending.is_some() {
            let _ = trogonai_harness_core::app_pending_submission_runtime::AppPendingSubmissionRuntime::accept_presented_prompt(
                &mut submission,
                turn_id,
            );
        }
    }

    pub(super) fn write_worker_error(&self, error: &str, generation: u64) {
        let gate = self
            .publication
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *gate || self.publication_generation.load(Ordering::SeqCst) != generation {
            return;
        }
        self.program_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .note_worker_failure();
        let Ok(mut transcript) = self.transcript.lock() else {
            return;
        };
        transcript.write_transcript(format!("\nError: {error}\n").as_bytes(), true);
    }

    /// Waits until the UI has drawn the card of the prompt just taken.
    ///
    /// The card reaches the transcript through a worker event, but streamed
    /// reply text is appended to it directly. A turn that ran before the UI
    /// collected the event could leave its reply above its own prompt.
    fn wait_for_prompt_card(&self, turn: trogonai_harness_types::TurnId, epoch: u64) {
        let worker = self.worker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if worker.pending_event_count() > 0 {
            let turn_id = turn.get();
            trace_log!(self.tracer, "worker", "waiting for the prompt card turn_id={turn_id}");
        }
        drop(self.wait_while_events_pending(worker, epoch));
    }

    /// Waits until the UI has collected every worker event, the worker shuts
    /// down, or the publication epoch is no longer `epoch`.
    ///
    /// A session transition replaces the epoch, then waits on this worker from
    /// the UI thread, so the events of the old epoch are never collected.
    fn wait_while_events_pending<'a>(
        &self,
        mut worker: std::sync::MutexGuard<'a, WorkerRuntime>,
        epoch: u64,
    ) -> std::sync::MutexGuard<'a, WorkerRuntime> {
        while worker.pending_event_count() > 0
            && !self.worker_shutdown.load(Ordering::SeqCst)
            && self.publication_generation.load(Ordering::SeqCst) == epoch
        {
            worker = self
                .worker_cv
                .wait_timeout(worker, Duration::from_millis(50))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        worker
    }

    pub(super) fn worker_loop(&self) {
        struct SettleOnExit<'a>(&'a NativeTurnRuntime);
        impl Drop for SettleOnExit<'_> {
            fn drop(&mut self) {
                if self.0.worker_shutdown.load(Ordering::SeqCst) {
                    self.0.settle_accepted_completions();
                }
            }
        }
        let _settlement = SettleOnExit(self);
        loop {
            let prompt = {
                let mut worker = self.worker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                loop {
                    if self.worker_shutdown.load(Ordering::SeqCst) {
                        return;
                    }
                    if worker.pending_event_count() == 0
                        && let Some(prompt) = worker.try_take_next_prompt(&self.tracer)
                    {
                        break prompt;
                    }
                    // Finalize enqueues under the turn-start hold, then releases
                    // it. If that release is missed, queued work would wait
                    // forever. Recover once something is actually on the queue.
                    if worker.queued_prompt_count() > 0 && worker.is_turn_start_held() && !worker.is_processing() {
                        worker.release_turn_start_hold(&self.tracer);
                        continue;
                    }
                    worker = self
                        .worker_cv
                        .wait_timeout(worker, Duration::from_millis(50))
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .0;
                }
            };

            let completed_turn = prompt.turn_id;
            let direct_command = self.take_direct_command(completed_turn);
            let original_epoch = self.take_admitted_prompt_epoch(completed_turn);
            let completed_epoch = original_epoch.as_ref().copied().unwrap_or(u64::MAX);
            self.accept_pending_presented_prompt(prompt.turn_id, completed_epoch);
            self.wait_for_prompt_card(completed_turn, completed_epoch);
            if self.worker_shutdown.load(Ordering::SeqCst) {
                return;
            }
            let result = original_epoch.and_then(|generation| {
                self.process_queued_prompt_with_authority(
                    prompt,
                    NativePromptAuthority {
                        generation,
                        turn: Some(completed_turn),
                    },
                    direct_command,
                )
            });
            if let Err(error) = result {
                self.write_worker_error(&error, completed_epoch);
            }
            {
                let gate = self
                    .publication
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *gate {
                    return;
                }
                if self.publication_generation.load(Ordering::SeqCst) == completed_epoch {
                    self.end_turn_activity();
                }
            }
            {
                let worker = self.worker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut worker = self.wait_while_events_pending(worker, completed_epoch);
                if self.worker_shutdown.load(Ordering::SeqCst) {
                    return;
                }
                if worker.active_turn_id() != Some(completed_turn) {
                    continue;
                }
                worker.finish_processing(&self.tracer);
                if self.publication_generation.load(Ordering::SeqCst) == completed_epoch {
                    self.program_status
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .note_worker_settled();
                }
            }
            self.worker_cv.notify_one();
        }
    }
}

impl NativeTurnRuntime {
    pub(super) fn settle_accepted_completions(&self) {
        self.discard_pending_authorities();
        self.park_turn_writable();
        let parked = self
            .pending_finished_prompt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let events = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_events();
        for finished in events
            .into_iter()
            .filter_map(|event| match event {
                WorkerEvent::FinishPrompt(finished) => Some(*finished),
                _ => None,
            })
            .chain(parked)
        {
            // Settle failures are recorded by the settle path itself.
            let _ = self.settle_accepted_completion(finished);
        }
    }

    fn settle_accepted_completion(&self, finished: FinishedPrompt) -> Result<(), String> {
        let accepted = match finished
            .queued_turn_id
            .map(|turn| self.accepted_completion_owner(turn))
            .transpose()
        {
            Ok(accepted) => accepted.flatten(),
            Err(error) => return Err(self.settle_failed(SettleFailure::Failed(error))),
        };
        self.settle_completion_with_owner(finished, accepted, None)
    }

    fn settle_completion_with_owner(
        &self,
        finished: FinishedPrompt,
        accepted: Option<native_turn_queue::AcceptedCompletionOwner>,
        authority: Option<NativePromptAuthority>,
    ) -> Result<(), String> {
        match self.settle_completion(finished, accepted, authority) {
            Err(failure) => Err(self.settle_failed(failure)),
            Ok(()) => Ok(()),
        }
    }

    /// Records a settle failure that is not a refused save, and returns its message.
    ///
    /// A refused save is recorded by the interaction layer and cleared when its
    /// kept turn is written, so settling must not record it again.
    fn settle_failed(&self, failure: SettleFailure) -> String {
        match failure {
            SettleFailure::Failed(message) => {
                self.session_persistence
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .record_shutdown_failure(message.clone());
                message
            }
            SettleFailure::SaveRefused(message) => message,
        }
    }

    fn settle_completion(
        &self,
        finished: FinishedPrompt,
        accepted: Option<native_turn_queue::AcceptedCompletionOwner>,
        authority: Option<NativePromptAuthority>,
    ) -> Result<(), SettleFailure> {
        let failed = |message: &str| SettleFailure::Failed(message.to_owned());
        let mut persistence = self
            .session_persistence
            .lock()
            .map_err(|_| failed("session persistence lock poisoned"))?;
        if let Some(authority) = authority {
            let gate = self
                .publication
                .lock()
                .map_err(|_| failed("publication lock poisoned"))?;
            if !*gate
                || self.publication_generation.load(Ordering::SeqCst) != authority.generation
                || finished.queued_turn_id != authority.turn
            {
                return Err(failed("finished prompt no longer owns its shutdown epoch"));
            }
        }
        if finished.queued_turn_id.is_some()
            && !accepted
                .as_ref()
                .zip(persistence.writable())
                .is_some_and(|(owner, writable)| owner.matches(writable))
        {
            return Err(failed("finished prompt no longer owns the current session writer"));
        }
        let session_id = persistence.writable().map(|writer| writer.active_id().clone());
        let (input, output) = persistence
            .writable()
            .map(|writer| {
                let state = writer.state();
                (state.total_input_tokens, state.total_output_tokens)
            })
            .unwrap_or((0, 0));
        let mut session = self
            .session
            .lock()
            .map_err(|_| failed("session runtime lock poisoned"))?;
        let host = SessionHost {
            clock: &self.clock_handle,
            timer: self.timer.as_ref(),
            entropy: self.entropy.as_ref(),
            cancel: &self.cancel,
            tracer: &self.tracer,
        };
        let timestamp = UnixMillis::from_system_time(self.clock_handle.now()).unwrap_or(UnixMillis::new(0));
        match block_on(persistence.append_finished_prompt(
            &mut session,
            &finished,
            input,
            output,
            None,
            timestamp,
            HistoryAppendMode::FinishedPrompt,
            &host,
        ))
        .map_err(|error| SettleFailure::Failed(error.to_string()))?
        {
            HistoryAppendOutcome::Committed => {}
            HistoryAppendOutcome::CommittedWithPersistenceFailure(reason) => {
                return Err(SettleFailure::SaveRefused(reason));
            }
            HistoryAppendOutcome::Uncommitted => {
                return Err(SettleFailure::Failed("finished prompt was not committed".into()));
            }
        }
        drop(session);
        drop(persistence);
        if let (Some(session), Some(turn)) = (session_id, finished.queued_turn_id) {
            self.finish_confirmed_history(&session, turn)
                .map_err(SettleFailure::Failed)?;
        }
        Ok(())
    }
}

/// The interactive transcript, as the place a live turn's full-only detail
/// records go.
struct FullDetailSink(Arc<std::sync::Mutex<TranscriptRuntime>>);

/// Why settling a finished prompt failed.
enum SettleFailure {
    /// The turn's save was refused. The interaction layer records it, and writing
    /// the kept turn clears it, so settling must not record it again.
    SaveRefused(String),
    /// Anything else settling the turn failed with.
    Failed(String),
}

/// The interactive transcript keeps a live turn's full-only detail records.
impl trogonai_harness_cli::ask::run::FullDetailTranscript for FullDetailSink {
    fn append_full_detail_record(&self, notice: trogonai_harness_types::SemanticNotice, created_at_ms: i64) {
        // A poisoned transcript has stopped drawing; losing a detail record it
        // would never show is the same outcome the turn already had.
        if let Ok(mut transcript) = self.0.lock() {
            transcript.append_full_detail_record(notice, created_at_ms);
        }
    }
}
