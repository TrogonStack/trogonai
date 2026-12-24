use super::*;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use trogonai_harness_host::private_state::{HostFailureError, LeafName, Opened, PrivateFileHandle, Stat};

#[derive(Default)]
struct ReadGate {
    enabled: AtomicBool,
    all_reads: AtomicBool,
    log_reads: AtomicBool,
    entered: AtomicBool,
    released: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl ReadGate {
    async fn wait(&self, artifact: bool) {
        if !(artifact || self.all_reads.load(Ordering::Acquire)) || !self.enabled.load(Ordering::Acquire) {
            return;
        }
        std::future::poll_fn(|context| {
            self.entered.store(true, Ordering::Release);
            if self.released.load(Ordering::Acquire) {
                return Poll::Ready(());
            }
            *self.waker.lock().unwrap() = Some(context.waker().clone());
            Poll::Pending
        })
        .await;
    }

    fn release(&self) {
        self.released.store(true, Ordering::Release);
        if let Some(waker) = self.waker.lock().unwrap().take() {
            waker.wake();
        }
    }
}

#[test]
fn native_session_loading_leaves_runtime_mutexes_available_during_private_reads() {
    assert_native_session_read_locks(false);
    assert_native_session_read_locks(true);
}

fn assert_native_session_read_locks(log_only: bool) {
    let gate = Arc::new(ReadGate::default());
    let wrapper_gate = gate.clone();
    with_native_writable_tool_result_runtime_and_home(
        move |home| {
            Arc::new(GateDir {
                inner: home,
                gate: wrapper_gate,
                artifact: false,
            })
        },
        |runtime, _| {
            let id = runtime.writable.lock().unwrap().as_ref().unwrap().active_id().clone();
            drop(runtime.writable.lock().unwrap().take());
            runtime.launch.lock().unwrap().requested_resume = Some(LaunchResumeTarget::Id(id.as_str().to_owned()));
            gate.all_reads.store(!log_only, Ordering::Release);
            gate.log_reads.store(log_only, Ordering::Release);
            gate.enabled.store(true, Ordering::Release);
            let mut resume = std::pin::pin!(runtime.resume_selected_session());
            let mut context = Context::from_waker(Waker::noop());
            assert!(resume.as_mut().poll(&mut context).is_pending());
            assert!(gate.entered.load(Ordering::Acquire));
            assert!(runtime.transcript.try_lock().is_ok());
            assert!(runtime.worker.try_lock().is_ok());
            assert!(runtime.writable.try_lock().is_ok());
            assert!(runtime.session.try_lock().is_ok());
            assert!(runtime.session_persistence.try_lock().is_ok());
            gate.release();
            assert!(block_on(resume.as_mut()).expect("the actual native load completes"));
            assert_eq!(runtime.writable.lock().unwrap().as_ref().unwrap().active_id(), &id);
        },
    );
}

struct GateDir {
    inner: Arc<dyn PrivateDirHandle>,
    gate: Arc<ReadGate>,
    artifact: bool,
}

impl GateDir {
    fn directory(&self, inner: Arc<dyn PrivateDirHandle>, name: &LeafName) -> Arc<dyn PrivateDirHandle> {
        Arc::new(Self {
            inner,
            gate: self.gate.clone(),
            artifact: self.artifact || name.as_str() == "tool-results",
        })
    }

    fn file(&self, inner: Box<dyn PrivateFileHandle>, name: &LeafName) -> Box<dyn PrivateFileHandle> {
        Box::new(GateFile {
            inner,
            gate: self.gate.clone(),
            artifact: self.artifact || (self.gate.log_reads.load(Ordering::Acquire) && name.as_str() == "events.jsonl"),
        })
    }

    fn opened_file(
        &self,
        value: Opened<Box<dyn PrivateFileHandle>>,
        name: &LeafName,
    ) -> Opened<Box<dyn PrivateFileHandle>> {
        match value {
            Opened::Created(file) => Opened::Created(self.file(file, name)),
            Opened::Existing(file) => Opened::Existing(self.file(file, name)),
        }
    }
}

#[async_trait::async_trait]
impl PrivateDirHandle for GateDir {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        self.inner.stat().await
    }
    async fn stat_child(&self, name: &LeafName) -> Result<Option<Stat>, HostFailureError> {
        self.inner.stat_child(name).await
    }
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        self.inner.set_permissions(mode).await
    }
    async fn sync(&self) -> Result<(), HostFailureError> {
        self.inner.sync().await
    }
    async fn children(&self) -> Result<Vec<LeafName>, HostFailureError> {
        self.inner.children().await
    }
    async fn open_or_create_child_dir(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        Ok(match self.inner.open_or_create_child_dir(name, mode).await? {
            Opened::Created(dir) => Opened::Created(self.directory(dir, name)),
            Opened::Existing(dir) => Opened::Existing(self.directory(dir, name)),
        })
    }
    async fn open_or_create_child_file(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Box<dyn PrivateFileHandle>>, HostFailureError> {
        Ok(self.opened_file(self.inner.open_or_create_child_file(name, mode).await?, name))
    }
    async fn open_child_dir(&self, name: &LeafName) -> Result<Option<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        Ok(self
            .inner
            .open_child_dir(name)
            .await?
            .map(|dir| self.directory(dir, name)))
    }
    async fn open_child_file(&self, name: &LeafName) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        Ok(self
            .inner
            .open_child_file(name)
            .await?
            .map(|file| self.file(file, name)))
    }
    async fn open_existing_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        Ok(self
            .inner
            .open_existing_child_file(name)
            .await?
            .map(|file| self.file(file, name)))
    }
    async fn open_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        Ok(self
            .inner
            .open_linked_child_file(name)
            .await?
            .map(|file| self.file(file, name)))
    }
    async fn open_existing_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        Ok(self
            .inner
            .open_existing_linked_child_file(name)
            .await?
            .map(|file| self.file(file, name)))
    }
    async fn create_temp_child(
        &self,
        base: &LeafName,
        mode: Mode,
    ) -> Result<(LeafName, Box<dyn PrivateFileHandle>), HostFailureError> {
        let (name, file) = self.inner.create_temp_child(base, mode).await?;
        Ok((name, self.file(file, base)))
    }
    async fn rename_child(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        self.inner.rename_child(from, to).await
    }
    async fn rename_child_exclusive(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        self.inner.rename_child_exclusive(from, to).await
    }
    async fn rename_child_into(
        &self,
        from: &LeafName,
        into: &dyn PrivateDirHandle,
        to: &LeafName,
    ) -> Result<(), HostFailureError> {
        let into = (into as &dyn std::any::Any)
            .downcast_ref::<GateDir>()
            .map_or(into, |dir| dir.inner.as_ref());
        self.inner.rename_child_into(from, into, to).await
    }
    async fn remove_child(&self, name: &LeafName) -> Result<(), HostFailureError> {
        self.inner.remove_child(name).await
    }
}

struct GateFile {
    inner: Box<dyn PrivateFileHandle>,
    gate: Arc<ReadGate>,
    artifact: bool,
}

#[async_trait::async_trait]
impl PrivateFileHandle for GateFile {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        self.inner.stat().await
    }
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        self.inner.set_permissions(mode).await
    }
    async fn read_all(&self, limit: usize) -> Result<Vec<u8>, HostFailureError> {
        self.gate.wait(self.artifact).await;
        self.inner.read_all(limit).await
    }
    async fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, HostFailureError> {
        self.gate.wait(self.artifact).await;
        self.inner.read_range(offset, len).await
    }
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), HostFailureError> {
        self.inner.write_all(bytes).await
    }
    async fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), HostFailureError> {
        self.inner.write_at(offset, bytes).await
    }
    async fn set_length(&mut self, length: u64) -> Result<(), HostFailureError> {
        self.inner.set_length(length).await
    }
    async fn sync(&self) -> Result<(), HostFailureError> {
        self.inner.sync().await
    }
    async fn try_lock(&self) -> Result<bool, HostFailureError> {
        self.inner.try_lock().await
    }
    fn unlock(&self) {
        self.inner.unlock();
    }
}

#[test]
fn replay_artifact_io_leaves_the_transcript_worker_and_writer_slots_available() {
    let gate = Arc::new(ReadGate::default());
    let wrapper_gate = gate.clone();
    with_native_writable_tool_result_runtime_and_home(
        move |home| {
            Arc::new(GateDir {
                inner: home,
                gate: wrapper_gate,
                artifact: false,
            })
        },
        |runtime, _| {
            let mut turn = diff_spill_turn("gated-replay", b'g');
            spill_turn_for_resume(runtime, &mut turn);
            assert_after_content_spilled(&turn);
            let mut state = runtime.writable.lock().unwrap().as_ref().unwrap().state().clone();
            state.history = trogonai_harness_session::DurableHistory::new(vec![turn.clone()]);
            gate.enabled.store(true, Ordering::Release);
            let mut replay = std::pin::pin!(native_worker::replay_saved_session(runtime, &state));
            let mut context = Context::from_waker(Waker::noop());
            assert!(replay.as_mut().poll(&mut context).is_pending());
            assert!(
                gate.entered.load(Ordering::Acquire),
                "the real artifact read reached the gate"
            );
            assert!(
                runtime.transcript.try_lock().is_ok(),
                "replay IO must not own the transcript mutex"
            );
            assert!(
                runtime.worker.try_lock().is_ok(),
                "replay IO must not own the worker mutex"
            );
            assert!(
                runtime.writable.try_lock().is_ok(),
                "replay IO must not own the writer slot mutex"
            );
            assert!(runtime.session.try_lock().is_ok());
            assert!(runtime.session_persistence.try_lock().is_ok());
            gate.release();
            block_on(replay.as_mut()).expect("replay completes after the actual read is released");
            let full = resolve_diff_for_turn(runtime, &turn)
                .and_then(|diff| diff.full)
                .expect("the spilled content was restored");
            assert_eq!(full.content().iter().filter(|byte| **byte == b'g').count(), 32 * 1024);
        },
    );
}

fn recorded(provider: Option<ProviderId>, model: &str) -> trogonai_harness_session::DurableSessionPreferences {
    let mut preferences =
        trogonai_harness_session::DurableSessionPreferences::new(ModelId::new(model).expect("a model id"));
    preferences.provider = provider.map(Box::new);
    preferences
}

fn route(runtime: &NativeAppRuntimeComposition<'_>) -> (ProviderId, String, String) {
    let startup = runtime.startup().expect("the fixture has startup state");
    (
        startup.active_provider,
        startup.selected_model.clone(),
        runtime.session_commands.lock().unwrap().model.as_str().to_owned(),
    )
}

#[test]
fn a_resumed_session_recorded_on_this_provider_brings_its_model_back() {
    with_native_writable_tool_result_runtime(|runtime| {
        let (provider, _, _) = route(runtime);

        block_on(runtime.restore_saved_route(&recorded(Some(provider), "recorded/model")))
            .expect("the route is restored");

        assert_eq!(
            route(runtime),
            (provider, "recorded/model".to_owned(), "recorded/model".to_owned())
        );
    });
}

#[test]
fn a_resumed_session_that_records_no_provider_leaves_the_route_alone() {
    with_native_writable_tool_result_runtime(|runtime| {
        let before = route(runtime);

        block_on(runtime.restore_saved_route(&recorded(None, "recorded/model"))).expect("nothing to restore");

        // Sessions saved before a provider was recorded saved a placeholder
        // model too. It names nothing the run should move to.
        assert_eq!(route(runtime), before);
    });
}

#[test]
fn a_recorded_provider_the_run_cannot_reach_leaves_the_route_and_model_alone() {
    with_native_writable_tool_result_runtime(|runtime| {
        let before = route(runtime);
        let elsewhere = if before.0 == ProviderId::Codex {
            ProviderId::Grok
        } else {
            ProviderId::Codex
        };

        block_on(runtime.restore_saved_route(&recorded(Some(elsewhere), "recorded/model")))
            .expect("the session still opens");

        // The model was recorded beside another provider. Without that
        // provider it is not restored either.
        assert_eq!(route(runtime), before);
    });
}

#[test]
fn a_model_named_for_the_run_outranks_the_one_a_resumed_session_records() {
    with_native_writable_tool_result_runtime(|runtime| {
        let before = route(runtime);
        {
            let mut startup = runtime.startup.lock().unwrap();
            let mut named = StartupState::clone(startup.as_ref().expect("startup state"));
            named.model_source = trogonai_harness_config::layers::ConfigSource::ProcessOverride;
            *startup = Some(Arc::new(named));
        }

        block_on(runtime.restore_saved_route(&recorded(Some(before.0), "recorded/model")))
            .expect("the route is restored");

        assert_eq!(route(runtime), before);
    });
}

#[test]
fn a_resume_of_a_session_that_is_not_there_is_an_error_not_an_ordinary_nothing_saved() {
    with_native_writable_tool_result_runtime(|runtime| {
        drop(runtime.writable.lock().unwrap().take());
        runtime.launch.lock().unwrap().requested_resume = Some(LaunchResumeTarget::Id("no-such-session".to_owned()));

        let refused = block_on(trogonai_harness_core::app::AppRuntimeComposition::resume_selected_session(runtime))
            .expect_err("a named session that is not saved is not resumed");

        assert!(!refused.is_nothing_saved(), "{refused:?}");
        assert!(!refused.to_string().is_empty());
        assert!(runtime.writable.lock().unwrap().is_none(), "nothing was installed");
    });
}

#[test]
fn a_picker_launch_resumes_nothing_until_a_session_is_chosen() {
    with_native_writable_tool_result_runtime(|runtime| {
        runtime.launch.lock().unwrap().requested_resume = Some(LaunchResumeTarget::Pick);

        assert!(
            !block_on(trogonai_harness_core::app::AppRuntimeComposition::resume_selected_session(runtime))
                .expect("a picker launch has nothing to refuse"),
        );
    });
}
