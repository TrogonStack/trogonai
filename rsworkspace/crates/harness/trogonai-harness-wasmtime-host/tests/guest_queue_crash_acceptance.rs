//! Recovery of acknowledged idle guest queues after an owned process is killed.
//! This does not exercise interruption during provider execution or power loss.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test reads variables the person or harness running it sets to locate artifacts or to opt in; a test binary has no injected environment"
    )
)]

#[path = "support/native_image_disk.rs"]
mod native_image_disk;
mod support;
#[allow(dead_code, reason = "shared disk fixture also supports ACP and role acceptance")]
#[path = "support/wasm_restart_disk.rs"]
mod wasm_restart_disk;

use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::{CancelToken, LeafName, PrivateStore};
use trogonai_harness_host_native::{BlockingTimer, SystemClock};
use trogonai_harness_types::{FinishReason, ModelId, ProviderCompletion, SessionId};
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::Disposition;
use trogonai_harness_wasmtime_host::guest_journal::JournalAuthority;
use trogonai_harness_wasmtime_host::native_journal::NativeJournalStore;
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, embed, embed_linker, engine, store,
};
use wasm_restart_disk::Disk;
use wasmtime::component::ResourceAny;

const WORKER_ROOT: &str = "TROGONAI_AGENT_GUEST_QUEUE_CRASH_WORKER_ROOT";
const JOURNAL_ID: &str = "process-kill-queue";
const INPUTS: [(&str, &str); 2] = [("one", "first queued input"), ("two", "second queued input")];

struct Provider(Arc<AtomicUsize>);

#[async_trait]
impl HostProviderBackend for Provider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let index = self.0.fetch_add(1, Ordering::SeqCst);
        assert!(index < INPUTS.len(), "a queue input ran more than once");
        assert!(
            format!("{request:?}").contains(INPUTS[index].1),
            "queue inputs must run in their admitted order"
        );
        Ok(Box::pin(futures_util::stream::iter([
            Ok(StreamEvent::Content("queue answer".into())),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                content: Some("queue answer".into()),
                finish_reason: Some(FinishReason::Stop),
                ..Default::default()
            }))),
        ])))
    }
}

async fn journal(disk: &Disk) -> anyhow::Result<Arc<NativeJournalStore>> {
    let directory = PrivateStore::new(trogonai_harness_host_native::open_private_dir(&disk.root)?);
    let directory = directory.child(&LeafName::new("component-journals")?).await?;
    Ok(Arc::new(NativeJournalStore::new(
        directory,
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        CancelToken::new(),
    )))
}

struct Guest {
    store: wasmtime::Store<HostState>,
    instance: embed::Embed,
    session: ResourceAny,
    id: SessionId,
}

impl Guest {
    async fn open(
        disk: &Disk,
        calls: Arc<AtomicUsize>,
        reopen: Option<&SessionId>,
        component_digest: &str,
    ) -> anyhow::Result<Self> {
        let backend = disk.backend().await?;
        let scope = disk.scope();
        let disk_journal = journal(disk).await?;
        let journal_id = JournalId::new(JOURNAL_ID)?;
        let mut state = HostState::native(
            HostStores::in_memory().with_sessions(backend),
            NativeCapabilityOptions::default().with_workspace_info(disk.info()),
        )
        .with_store_scope(scope.clone())
        .with_provider_service(support::host_provider_service(Arc::new(Provider(calls))));
        if let Some(id) = reopen {
            state.admit_session_root(id.clone())?;
            disk_journal.takeover(&journal_id).await?;
            state = state.with_journal_authority(
                JournalAuthority::new(scope.clone(), id.clone(), disk_journal.clone(), journal_id.clone()).await?,
            );
        }
        let engine = engine()?;
        let component = support::load_embed_for_worker(&engine, &disk.root, component_digest)?;
        let mut store = store(&engine, state);
        let instance = embed::Embed::instantiate_async(&mut store, &component, &embed_linker(&engine)?).await?;
        let agent = instance.trogonstack_trogonai_agent();
        let configuration = Some(br#"{"defaultModel":"rust/test1"}"#.to_vec());
        let session = store
            .run_concurrent(async |accessor| match reopen {
                Some(id) => agent.call_reopen(accessor, id.as_str().to_owned(), configuration).await,
                None => agent.call_open(accessor, configuration).await,
            })
            .await??
            .map_err(|error| anyhow::anyhow!("open/reopen: {error:?}"))?;
        let id = SessionId::new(
            store
                .run_concurrent(async |accessor| agent.session().call_id(accessor, session).await)
                .await??,
        )?;
        if let Some(expected) = reopen {
            assert_eq!(&id, expected);
        } else {
            store
                .data_mut()
                .grant_journal_authority(JournalAuthority::new(scope, id.clone(), disk_journal, journal_id).await?);
            store
                .run_concurrent(async |accessor| agent.session().call_attach_journal(accessor, session).await)
                .await??
                .map_err(|error| anyhow::anyhow!("attach: {error:?}"))?;
        }
        Ok(Self {
            store,
            instance,
            session,
            id,
        })
    }

    async fn follow_up(&mut self, request: &str, text: &str, expected: Disposition) -> anyhow::Result<Option<String>> {
        let agent = self.instance.trogonstack_trogonai_agent();
        let session = self.session;
        let receipt = self
            .store
            .run_concurrent(async |accessor| {
                agent
                    .session()
                    .call_follow_up(accessor, session, request.into(), text.into(), Vec::new())
                    .await
            })
            .await??;
        assert_eq!(receipt.request_id, request);
        assert_eq!(receipt.disposition, expected, "{receipt:?}");
        Ok(receipt.message)
    }

    async fn pending(&mut self) -> anyhow::Result<Vec<String>> {
        let agent = self.instance.trogonstack_trogonai_agent();
        let session = self.session;
        self.store
            .run_concurrent(async |accessor| agent.session().call_pending_inputs(accessor, session).await)
            .await??
            .map_err(|error| anyhow::anyhow!("pending: {error:?}"))
    }

    async fn run_pending(&mut self, request: &str, input: &str, expected: Disposition) -> anyhow::Result<()> {
        let agent = self.instance.trogonstack_trogonai_agent();
        let session = self.session;
        let receipt = self
            .store
            .run_concurrent(async |accessor| {
                agent
                    .session()
                    .call_run_pending(accessor, session, request.into(), input.into())
                    .await
            })
            .await??;
        assert_eq!(receipt.request_id, request);
        assert_eq!(receipt.disposition, expected, "{receipt:?}");
        Ok(())
    }

    async fn finished(&mut self, request: &str) -> anyhow::Result<()> {
        let agent = self.instance.trogonstack_trogonai_agent();
        let session = self.session;
        tokio::time::timeout(
            support::HANG_GUARD,
            self.store.run_concurrent(async |accessor| {
                loop {
                    let receipt = agent
                        .session()
                        .call_command_status(accessor, session, request.into())
                        .await?;
                    if receipt.disposition != Disposition::Pending {
                        anyhow::ensure!(
                            receipt.disposition == Disposition::Accepted,
                            "queue failed: {receipt:?}"
                        );
                        return Ok::<_, anyhow::Error>(());
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }),
        )
        .await???;
        Ok(())
    }

    async fn check_retries(&mut self, messages: &[Option<String>; 2]) -> anyhow::Result<()> {
        for (index, (request, text)) in INPUTS.iter().enumerate() {
            assert_eq!(
                self.follow_up(request, text, Disposition::Accepted).await?,
                messages[index],
                "exact retry must retain the original receipt"
            );
            self.follow_up(request, "changed queued payload", Disposition::Rejected)
                .await?;
        }
        Ok(())
    }
}

#[test]
fn queue_crash_subprocess_worker() -> anyhow::Result<()> {
    let Some(root) = std::env::var_os(WORKER_ROOT).map(PathBuf::from) else {
        return Ok(());
    };
    let component_digest = std::env::var(support::WORKER_COMPONENT_DIGEST_ENV)?;
    // Only the parent owns removal of the disk fixture after the worker dies.
    let disk = std::mem::ManuallyDrop::new(Disk {
        workspace: root.join("workspace"),
        root,
    });
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let calls = Arc::new(AtomicUsize::new(0));
            let mut guest = Guest::open(&disk, calls.clone(), None, &component_digest).await?;
            let messages = [
                guest.follow_up(INPUTS[0].0, INPUTS[0].1, Disposition::Accepted).await?,
                guest.follow_up(INPUTS[1].0, INPUTS[1].1, Disposition::Accepted).await?,
            ];
            guest.check_retries(&messages).await?;
            assert_eq!(guest.pending().await?, ["follow_up/one", "follow_up/two"]);
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            std::fs::write(disk.root.join("accepted-receipts.json"), serde_json::to_vec(&messages)?)?;
            std::fs::write(disk.root.join("ready.pending"), guest.id.as_str())?;
            std::fs::rename(disk.root.join("ready.pending"), disk.root.join("ready"))?;
            guest
                .store
                .run_concurrent(async |_| std::future::pending::<()>().await)
                .await?;
            anyhow::bail!("the queue worker must remain alive until its owner kills it")
        })
}

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn killed_idle_guest_preserves_acknowledged_queue_order_and_consumes_each_identity_once() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let component_digest = support::precompile_embed_for_worker(&disk.root)?;
    let log_path = disk.root.join("worker.log");
    let log = std::fs::File::create(&log_path)?;
    let mut child = OwnedChild(
        Command::new(std::env::current_exe()?)
            .args(["--exact", "queue_crash_subprocess_worker", "--nocapture"])
            .env(WORKER_ROOT, &disk.root)
            .env(support::WORKER_COMPONENT_DIGEST_ENV, &component_digest)
            // The worker must load the parent's precompiled artifact, not
            // locate and compile the built `.wasm` itself.
            .env("CARGO_TARGET_DIR", disk.root.join("worker-without-components"))
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?,
    );
    let readiness = tokio::time::timeout(support::HANG_GUARD, async {
        while !disk.root.join("ready").is_file() {
            if let Some(exit) = child.0.try_wait()? {
                anyhow::bail!("queue worker exited before its durable receipts: {exit}");
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await;
    match readiness {
        Ok(Ok(())) => {}
        failure => anyhow::bail!(
            "queue worker readiness failed: {failure:?}; worker log: {}",
            std::fs::read_to_string(&log_path)?
        ),
    }
    let id = SessionId::new(std::fs::read_to_string(disk.root.join("ready"))?)?;
    let messages: [Option<String>; 2] =
        serde_json::from_slice(&std::fs::read(disk.root.join("accepted-receipts.json"))?)?;
    child.0.kill()?;
    let exit = child.0.wait()?;
    assert_eq!(exit.signal(), Some(9), "the owned worker must die from SIGKILL: {exit}");

    let calls = Arc::new(AtomicUsize::new(0));
    let mut guest = Guest::open(&disk, calls.clone(), Some(&id), &component_digest).await?;
    assert_eq!(calls.load(Ordering::SeqCst), 0, "reopen must not execute work");
    let pending = guest.pending().await?;
    assert_eq!(pending, ["follow_up/one", "follow_up/two"]);
    guest.check_retries(&messages).await?;
    assert_eq!(guest.pending().await?, pending);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    for (index, input) in pending.iter().enumerate() {
        let request = format!("drain-{index}");
        guest.run_pending(&request, input, Disposition::Pending).await?;
        guest.finished(&request).await?;
        assert_eq!(calls.load(Ordering::SeqCst), index + 1);
        guest.run_pending(&request, input, Disposition::Rejected).await?;
        guest
            .run_pending(&format!("repeat-{index}"), input, Disposition::Rejected)
            .await?;
        assert_eq!(calls.load(Ordering::SeqCst), index + 1);
        assert_eq!(guest.pending().await?, pending[index + 1..]);
    }
    drop(guest);

    let mut guest = Guest::open(&disk, calls.clone(), Some(&id), &component_digest).await?;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(guest.pending().await?.is_empty());
    guest.check_retries(&messages).await?;
    for input in pending {
        guest
            .run_pending(&format!("completed/{input}"), &input, Disposition::Rejected)
            .await?;
    }
    assert!(guest.pending().await?.is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    drop(guest);

    let state = disk.state(id.as_str()).await?;
    assert_eq!(state.id, id);
    let turns = state.history.turns();
    assert_eq!(turns.len(), INPUTS.len());
    for (turn, (_, text)) in turns.iter().zip(INPUTS) {
        assert_eq!(turn.user().expect("queued user turn").text.as_str(), text);
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[test]
fn precompiled_worker_artifact_is_bound_to_its_run_and_digest() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let engine = engine()?;
    let digest = support::precompile_embed_for_worker(&disk.root)?;
    support::load_embed_for_worker(&engine, &disk.root, &digest)?;
    assert!(
        support::precompile_embed_for_worker(&disk.root).is_err(),
        "the per-run artifact must not be overwritten"
    );
    let wrong = "0".repeat(digest.len());
    assert!(
        support::load_embed_for_worker(&engine, &disk.root, &wrong).is_err(),
        "a digest that does not match the parent's artifact must be refused"
    );
    let other_run = Disk::new()?;
    assert!(
        support::load_embed_for_worker(&engine, &other_run.root, &digest).is_err(),
        "a run must not use another run's precompiled artifact"
    );
    Ok(())
}
