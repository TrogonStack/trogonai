use super::*;
use trogonai_harness_wasmtime_host::durable_embed::exports::trogonstack::trogonai::durable_worker_v1::Suspension;
use trogonai_harness_wasmtime_host::residency::{
    ResidencyAdapter, ResidencyDecision, ResidencyOwner, ResidencyPolicy, ResidencyState, SleepDepth,
};

struct Code {
    engine: wasmtime::Engine,
    component: Component,
    dropped: Arc<AtomicUsize>,
}

impl Drop for Code {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

struct Live {
    harness: Harness,
    session: ResourceAny,
    worker: ResourceAny,
}

struct Adapter {
    artifact: PathBuf,
    directory: PathBuf,
    id: SessionId,
    first: WorkerClaim,
    authority: trogonai_harness_session::TurnAuthority,
    compiled: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
}

#[derive(Debug, thiserror::Error)]
#[error("suspension refused: {0:?}")]
struct SuspensionRefusalError(LifecycleError);

impl ResidencyAdapter for Adapter {
    type Live = Live;
    type CompiledCode = Code;
    type Suspended = Suspension;
    type Error = anyhow::Error;

    async fn suspend(&mut self, live: &mut Live) -> anyhow::Result<Suspension> {
        let lifecycle = live.harness.instance.trogonstack_trogonai_durable_worker_v1();
        let suspension = live
            .harness
            .store
            .run_concurrent(async |accessor| lifecycle.worker().call_suspend(accessor, live.worker).await)
            .await??
            .map_err(SuspensionRefusalError)?;
        assert_eq!(suspension.session_id, self.id.as_str());
        assert_eq!(suspension.journal_id, journal_id().as_str());
        assert_eq!(suspension.pending.len(), 1);
        assert_eq!(suspension.pending[0].producer_id, producer().as_str());
        assert_eq!(suspension.pending[0].operation_id, operation().id.as_str());
        assert_eq!(suspension.pending[0].call_id, operation().call.id.as_str());
        assert_eq!(
            suspension.pending[0].request_digest,
            operation().request_digest.to_string()
        );
        Ok(suspension)
    }

    async fn compile(&mut self) -> anyhow::Result<Code> {
        let engine = engine()?;
        let component = Component::from_file(&engine, &self.artifact)?;
        self.compiled.fetch_add(1, Ordering::SeqCst);
        Ok(Code {
            engine,
            component,
            dropped: self.dropped.clone(),
        })
    }

    async fn restore(&mut self, code: &Code, suspension: &Suspension) -> anyhow::Result<Live> {
        assert_eq!(suspension.session_id, self.id.as_str());
        let reopened = native_store(&self.directory);
        let inbox = ExternalInbox::new(reopened.store.clone(), journal_id(), producer());
        let pending = inbox.pending().await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].result, result());
        let receipt = inbox
            .accept(&operation().id, DeliveryId::new("delivery-1").unwrap(), result())
            .await
            .unwrap();
        assert_eq!(pending[0].receipt, receipt);
        let next = claim(reopened.as_ref(), Some(self.first.epoch()), "residency-restored").await;
        let persisted = reopened.store.clone();
        let mut fresh = Harness::new_bound_with(
            Some((reopened.store.clone(), next.clone())),
            false,
            &code.engine,
            &code.component,
        )
        .await;
        fresh.grant(reopened, self.id.clone(), next);
        let lifecycle = fresh.instance.trogonstack_trogonai_durable_worker_v1();
        let restored = fresh
            .store
            .run_concurrent(async |accessor| {
                lifecycle
                    .call_reopen(accessor, self.id.as_str().to_owned(), Some(OPEN.to_vec()))
                    .await
            })
            .await??
            .map_err(|error| anyhow::anyhow!("restoration refused: {error:?}"))?;
        let journal = Journal::open(persisted, journal_id()).await.unwrap();
        assert_eq!(
            journal.state().open_turn().unwrap().checkpoint().authority,
            self.authority
        );
        drop(journal);
        let started = fresh
            .store
            .run_concurrent(async |accessor| {
                lifecycle
                    .worker()
                    .call_activate(accessor, restored.worker, "continue".into())
                    .await
            })
            .await??;
        assert_eq!(started.disposition, Disposition::Pending);
        fresh.observe(restored.session).await;
        let agent = fresh.instance.trogonstack_trogonai_agent();
        tokio::time::timeout(
            Duration::from_secs(15),
            fresh.store.run_concurrent(async |accessor| {
                loop {
                    let status = agent
                        .session()
                        .call_command_status(accessor, restored.session, "continue".into())
                        .await
                        .unwrap();
                    if status.disposition == Disposition::Accepted {
                        assert!(status.message.is_none());
                        break;
                    }
                    assert_eq!(status.disposition, Disposition::Pending);
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            fresh.activity.calls.lock().unwrap().is_empty(),
            "restoring a sleeping owner must not redispatch"
        );
        {
            let requests = fresh.activity.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(
                requests[0]
                    .messages
                    .iter()
                    .filter(|message| matches!(message,
                        trogonai_harness_types::chat::Message::ToolResult { content, .. } if crate::support::runtime_note::without_note(content) == RESULT
                    ))
                    .count(),
                1
            );
        }
        assert!(
            inbox.pending().await.unwrap().is_empty(),
            "one logical result application"
        );
        assert_eq!(
            inbox
                .accept(&operation().id, DeliveryId::new("delivery-1").unwrap(), result())
                .await
                .unwrap(),
            receipt
        );
        Ok(Live {
            harness: fresh,
            session: restored.session,
            worker: restored.worker,
        })
    }
}

struct ExplicitPolicy;
impl ResidencyPolicy for ExplicitPolicy {
    type Context = SleepDepth;

    fn decide(&self, depth: &SleepDepth) -> ResidencyDecision {
        ResidencyDecision::Suspend(*depth)
    }
}

async fn real_residency_lifecycle(depth: SleepDepth) {
    let artifact =
        support::required_component(durable_bound_lifecycle::ARTIFACT).expect("official fresh bound component");
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "residency-original").await;
    let code_engine = engine().unwrap();
    let component = Component::from_file(&code_engine, &artifact).unwrap();
    let compiled = Arc::new(AtomicUsize::new(1));
    let dropped = Arc::new(AtomicUsize::new(0));
    let code = Code {
        engine: code_engine,
        component,
        dropped: dropped.clone(),
    };
    let mut harness = Harness::new_bound_with(
        Some((storage.store.clone(), first.clone())),
        false,
        &code.engine,
        &code.component,
    )
    .await;
    let (session, id) = harness.open().await;
    harness.grant(storage.clone(), id.clone(), first.clone());
    let worker = harness.attach(session).await.expect("admitted bound session attaches");
    harness.prompt(session).await;
    harness.pending(session).await;
    harness
        .wait_for_activity(session, |activity| activity.admitted.load(Ordering::SeqCst) == 1)
        .await;
    let activity = harness.activity.clone();
    let authority = Journal::open(storage.store.clone(), journal_id())
        .await
        .unwrap()
        .state()
        .open_turn()
        .unwrap()
        .checkpoint()
        .authority
        .clone();
    durable_bound_lifecycle::assert_captured_registration(&authority);
    let adapter = Adapter {
        artifact,
        directory: directory.0.clone(),
        id,
        first: first.clone(),
        authority: authority.clone(),
        compiled: compiled.clone(),
        dropped: dropped.clone(),
    };
    let mut owner = ResidencyOwner::new(
        adapter,
        code,
        Live {
            harness,
            session,
            worker,
        },
    );
    assert_eq!(owner.consider_sleep(&()).await.unwrap(), ResidencyState::Resident);
    assert_eq!(activity.remote_dispatches.load(Ordering::SeqCst), 1);
    assert_eq!(activity.live.load(Ordering::SeqCst), 1);
    let mut owner = owner.with_policy(ExplicitPolicy);
    let expected = match depth {
        SleepDepth::Light => ResidencyState::LightSleep,
        SleepDepth::Deep => ResidencyState::DeepSleep,
    };
    assert_eq!(owner.consider_sleep(&depth).await.unwrap(), expected);
    assert!(owner.live().is_none());
    assert_eq!(owner.compiled_code().is_some(), depth == SleepDepth::Light);
    assert_eq!(dropped.load(Ordering::SeqCst), usize::from(depth == SleepDepth::Deep));
    assert_eq!(activity.live.load(Ordering::SeqCst), 0);
    assert_eq!(activity.dropped.load(Ordering::SeqCst), 1);
    assert_eq!(activity.streams.load(Ordering::SeqCst), 0);
    assert_eq!(activity.remote_dispatches.load(Ordering::SeqCst), 1);
    assert!(storage.check(&first).is_err());
    let journal = Journal::open(storage.store.clone(), journal_id()).await.unwrap();
    assert_eq!(journal.state().open_turn().unwrap().checkpoint().authority, authority);
    drop(journal);
    drop(storage);
    let accepting = native_store(&directory.0);
    let accepted = ExternalInbox::new(accepting.store, journal_id(), producer())
        .accept(&operation().id, DeliveryId::new("delivery-1").unwrap(), result())
        .await
        .unwrap();
    let mut owner = owner.with_policy(trogonai_harness_wasmtime_host::residency::KeepResident);
    assert_eq!(owner.state(), expected);
    assert_eq!(owner.wake().await.unwrap(), ResidencyState::Resident);
    assert_eq!(
        compiled.load(Ordering::SeqCst),
        if depth == SleepDepth::Deep { 2 } else { 1 }
    );
    let restored_activity = owner.live().unwrap().harness.activity.clone();
    let reopened = native_store(&directory.0);
    assert_eq!(
        ExternalInbox::new(reopened.store, journal_id(), producer())
            .accept(&operation().id, DeliveryId::new("delivery-1").unwrap(), result())
            .await
            .unwrap(),
        accepted
    );
    let live = owner.live_mut().unwrap();
    live.worker.resource_drop_async(&mut live.harness.store).await.unwrap();
    live.session.resource_drop_async(&mut live.harness.store).await.unwrap();
    drop(owner);
    assert_eq!(restored_activity.live.load(Ordering::SeqCst), 0);
    assert_eq!(restored_activity.streams.load(Ordering::SeqCst), 0);
    assert_eq!(dropped.load(Ordering::SeqCst), compiled.load(Ordering::SeqCst));
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn light_policy_restores_real_suspended_work_without_redispatch() {
    real_residency_lifecycle(SleepDepth::Light).await;
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn deep_policy_recompiles_and_restores_real_suspended_work_without_redispatch() {
    real_residency_lifecycle(SleepDepth::Deep).await;
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn deep_policy_cannot_override_real_suspension_refusal() {
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "residency-unsupported").await;
    let mut harness = Harness::new(Some((storage.store.clone(), first.clone())), false).await;
    let (session, id) = harness.open().await;
    harness.grant(storage.clone(), id.clone(), first.clone());
    let worker = harness.attach(session).await.expect("actual journal owner attaches");
    harness.prompt(session).await;
    harness.pending(session).await;
    harness
        .wait_for_activity(session, |activity| activity.admitted.load(Ordering::SeqCst) == 1)
        .await;
    let activity = harness.activity.clone();
    let before = storage.load(&journal_id(), LoadBounds::default()).await.unwrap();
    let authority = Journal::open(storage.store.clone(), journal_id())
        .await
        .unwrap()
        .state()
        .open_turn()
        .unwrap()
        .checkpoint()
        .authority
        .clone();
    let compiled = Arc::new(AtomicUsize::new(1));
    let dropped = Arc::new(AtomicUsize::new(0));
    let (engine, component) = component();
    let code = Code {
        engine: engine.clone(),
        component: component.clone(),
        dropped: dropped.clone(),
    };
    let adapter = Adapter {
        artifact: PathBuf::new(),
        directory: directory.0.clone(),
        id,
        first: first.clone(),
        authority,
        compiled,
        dropped: dropped.clone(),
    };
    let mut owner = ResidencyOwner::new(
        adapter,
        code,
        Live {
            harness,
            session,
            worker,
        },
    )
    .with_policy(ExplicitPolicy);
    let refused = owner.consider_sleep(&SleepDepth::Deep).await.unwrap_err();
    assert!(matches!(
        &refused.downcast_ref::<SuspensionRefusalError>().unwrap().0,
        LifecycleError::Unsupported
    ));
    assert_eq!(owner.state(), ResidencyState::Resident);
    assert!(owner.live().is_some());
    assert!(owner.compiled_code().is_some());
    assert!(owner.suspended().is_none());
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    assert_eq!(activity.live.load(Ordering::SeqCst), 1);
    assert_eq!(activity.dropped.load(Ordering::SeqCst), 0);
    assert_eq!(activity.streams.load(Ordering::SeqCst), 1);
    assert_eq!(activity.remote_dispatches.load(Ordering::SeqCst), 1);
    assert_eq!(
        storage.load(&journal_id(), LoadBounds::default()).await.unwrap(),
        before
    );
    storage.check(&first).expect("refusal preserves the admitted claim");
    let live = owner.live_mut().unwrap();
    let agent = live.harness.instance.trogonstack_trogonai_agent();
    let status = live
        .harness
        .store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_command_status(accessor, session, "turn".into())
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.disposition, Disposition::Pending);
    let cancelled = live
        .harness
        .store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_cancel(accessor, session, "cancel-after-policy-refusal".into())
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cancelled.disposition, Disposition::Accepted);
    live.harness.released().await;
    live.worker.resource_drop_async(&mut live.harness.store).await.unwrap();
    live.session.resource_drop_async(&mut live.harness.store).await.unwrap();
}
