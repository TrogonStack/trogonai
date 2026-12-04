#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test reads variables the person or harness running it sets to locate artifacts or to opt in; a test binary has no injected environment"
    )
)]

use super::wasm_restart_disk::{Disk, decode};
use async_trait::async_trait;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::{CancelToken, LeafName, PrivateStore};
use trogonai_harness_host_native::{BlockingTimer, SystemClock};
use trogonai_harness_permissions::session_state::{
    ConfirmedDecision, ConfirmedRuleEvent, DisplayIdentity, RuleIdentity, RuleKey, RuleKind, SetRule,
};
use trogonai_harness_types::{FinishReason, ModelId, ProviderCompletion, ProviderUsage, SessionId};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::{session_store, types};
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::{
    CommandResult, Disposition, EmbeddedImage, InlineImage,
};
use trogonai_harness_wasmtime_host::guest_journal::JournalAuthority;
use trogonai_harness_wasmtime_host::native_journal::NativeJournalStore;
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, NativeSessionBackend, SessionBackend,
    StorageFuture, StoreScope, embed, embed_linker, engine, store,
};
use wasmtime::component::{Component, ResourceAny};

fn component_path() -> std::path::PathBuf {
    if let Some(directory) = std::env::var_os("TROGONAI_AGENT_COMPACTION_COMPONENT_DIR") {
        let path = std::path::PathBuf::from(directory).join("trogonai-embed.wasm");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .expect("workspace root");
        super::support::verify_provenance_at(&path, "trogonai-embed.wasm", root);
        path
    } else {
        super::support::required_component("trogonai-embed.wasm").expect("rebuilt embed component required")
    }
}

pub async fn journal(disk: &Disk) -> anyhow::Result<Arc<NativeJournalStore>> {
    let dir = PrivateStore::new(trogonai_harness_host_native::open_private_dir(&disk.root)?)
        .child(&LeafName::new("compaction-journal")?)
        .await?;
    Ok(Arc::new(NativeJournalStore::new(
        dir,
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        CancelToken::new(),
    )))
}

#[derive(Default)]
pub struct Provider {
    pub calls: AtomicUsize,
    pub requests: Mutex<Vec<ProviderRequest>>,
}

#[async_trait]
impl HostProviderBackend for Provider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").unwrap()])
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|e| ProviderError::Unauthorized(e.to_string()))?;
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(request);
        Ok(Box::pin(futures_util::stream::iter([
            Ok(StreamEvent::Content("COMPACTED_CONTEXT".into())),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                content: Some("COMPACTED_CONTEXT".into()),
                finish_reason: Some(FinishReason::Stop),
                usage: ProviderUsage {
                    input_tokens: Some(7),
                    output_tokens: Some(3),
                    ..Default::default()
                },
                ..Default::default()
            }))),
        ])))
    }
}

pub struct ProjectionFailure {
    native: Arc<NativeSessionBackend>,
    after_write: bool,
    usage_only: bool,
    cas_conflict: bool,
    armed: AtomicBool,
    pub injected: AtomicBool,
}
impl ProjectionFailure {
    pub fn new(native: Arc<NativeSessionBackend>, after_write: bool) -> Self {
        Self {
            native,
            after_write,
            usage_only: false,
            cas_conflict: false,
            armed: AtomicBool::new(false),
            injected: AtomicBool::new(false),
        }
    }

    pub fn observing(native: Arc<NativeSessionBackend>) -> Self {
        Self {
            native,
            after_write: false,
            usage_only: false,
            cas_conflict: false,
            armed: AtomicBool::new(false),
            injected: AtomicBool::new(true),
        }
    }

    pub fn usage_only(native: Arc<NativeSessionBackend>) -> Self {
        Self {
            native,
            after_write: false,
            usage_only: true,
            cas_conflict: false,
            armed: AtomicBool::new(false),
            injected: AtomicBool::new(false),
        }
    }

    pub fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    pub fn usage_conflict(native: Arc<NativeSessionBackend>) -> Self {
        let mut fault = Self::usage_only(native);
        fault.cas_conflict = true;
        fault.arm();
        fault
    }
}
impl SessionBackend for ProjectionFailure {
    fn application_permission(
        &self,
        scope: StoreScope,
        id: SessionId,
        event: trogonai_harness_permissions::session_state::ConfirmedRuleEvent,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>> {
        self.native.application_permission(scope, id, event)
    }
    fn requires_root_admission(&self) -> bool {
        self.native.requires_root_admission()
    }
    fn session_load(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<Option<types::VersionedBytes>, session_store::SessionError>> {
        self.native.session_load(scope, id)
    }
    fn session_commit(
        &self,
        scope: &StoreScope,
        id: String,
        value: Vec<u8>,
        revision: Option<Vec<u8>>,
    ) -> StorageFuture<'_, Result<Vec<u8>, session_store::SessionError>> {
        let compacted = decode(&value).is_ok_and(|state| state.history.context_start() > 0);
        let inject = !self.usage_only && compacted && !self.injected.swap(true, Ordering::SeqCst);
        if inject && !self.after_write {
            return Box::pin(async { Err(session_store::SessionError::Unavailable) });
        }
        let inspect = self.native.clone();
        let inspect_scope = scope.clone();
        let inspect_id = id.clone();
        let inspect_next = decode(&value).ok();
        Box::pin(async move {
            if self.usage_only && self.armed.load(Ordering::SeqCst) {
                let saved = inspect.session_load(&inspect_scope, inspect_id.clone()).await?;
                let current = saved.as_ref().and_then(|value| decode(&value.value).ok());
                let usage_only = current
                    .as_ref()
                    .zip(inspect_next.as_ref())
                    .is_some_and(|(current, next)| {
                        current.history == next.history
                            && next.reply_usage.receipts().len() > current.reply_usage.receipts().len()
                    });
                if usage_only && !self.injected.swap(true, Ordering::SeqCst) {
                    if !self.cas_conflict {
                        return Err(session_store::SessionError::Unavailable);
                    }
                    let saved = saved.expect("usage comparison loaded the canonical record");
                    let mut raced = current.expect("usage comparison decoded canonical state");
                    raced.updated_at = raced.updated_at.plus(Duration::from_millis(1)).unwrap();
                    let changed =
                        encode_stored_state(&saved.value, &raced).expect("the competing canonical state is valid");
                    let advanced = inspect
                        .session_commit(
                            &inspect_scope,
                            inspect_id.clone(),
                            changed,
                            Some(saved.revision.clone()),
                        )
                        .await?;
                    assert_ne!(advanced, saved.revision, "the actual CAS revision must advance");
                }
            }
            let result = self.native.session_commit(&inspect_scope, id, value, revision).await;
            if self.cas_conflict && self.injected.load(Ordering::SeqCst) {
                assert!(
                    matches!(&result, Err(session_store::SessionError::RevisionConflict)),
                    "the canonical store must refuse the stale CAS: {result:?}"
                );
            }
            if let Err(error) = &result {
                let current = inspect
                    .session_load(&inspect_scope, inspect_id)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|value| decode(&value.value).ok());
                let equality = current
                    .as_ref()
                    .zip(inspect_next.as_ref())
                    .map(|(current, next)| current.permission_state == next.permission_state);
                eprintln!(
                    "canonical component commit refused: {error:?}; permission equality={equality:?}; current rules={:?}, next rules={:?}",
                    current.as_ref().map(|state| state.permission_state.rules().len()),
                    inspect_next.as_ref().map(|state| state.permission_state.rules().len())
                );
            }
            let result = result?;
            if inject {
                return Err(session_store::SessionError::Unavailable);
            }
            Ok(result)
        })
    }
    fn session_list(
        &self,
        scope: &StoreScope,
    ) -> StorageFuture<'_, Result<Vec<session_store::SessionMetadata>, session_store::SessionError>> {
        self.native.session_list(scope)
    }
    fn session_remove(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>> {
        self.native.session_remove(scope, id)
    }
}

pub struct Guest {
    guest: wasmtime::Store<HostState>,
    instance: embed::Embed,
    session: ResourceAny,
    scope: StoreScope,
    pub id: String,
}
impl Guest {
    pub async fn confirm_permission(&self, id: SessionId) -> anyhow::Result<()> {
        self.guest
            .data()
            .confirm_application_permission(
                id,
                ConfirmedRuleEvent::Set(SetRule {
                    key: RuleKey::new(RuleKind::Command, RuleIdentity::new(b"retained-command".as_slice())?),
                    display_identity: DisplayIdentity::new(b"retained-command".as_slice())?,
                    decision: ConfirmedDecision::Deny,
                    expected_generation: None,
                }),
            )
            .await
            .map_err(|error| anyhow::anyhow!("confirm permission: {error:?}"))
    }
    pub async fn open(
        disk: &Disk,
        backend: Arc<dyn SessionBackend>,
        provider: Arc<Provider>,
        restore: Option<(&SessionId, Arc<NativeJournalStore>, JournalId)>,
    ) -> anyhow::Result<Self> {
        let engine = engine()?;
        let component = Component::from_file(&engine, component_path())?;
        let scope = disk.scope();
        let mut state = HostState::native(
            HostStores::in_memory().with_sessions(backend),
            NativeCapabilityOptions::default().with_workspace_info(disk.info()),
        )
        .with_store_scope(scope.clone())
        .with_provider_service(super::support::host_provider_service(provider));
        if let Some((id, journal, namespace)) = &restore {
            state.grant_journal_authority(
                JournalAuthority::new(scope.clone(), (*id).clone(), journal.clone(), namespace.clone()).await?,
            );
            state.admit_session_root((*id).clone())?;
        }
        let mut guest = store(&engine, state);
        let instance = embed::Embed::instantiate_async(&mut guest, &component, &embed_linker(&engine)?).await?;
        let agent = instance.trogonstack_trogonai_agent();
        let session = guest
            .run_concurrent(async |a| {
                if let Some((id, _, _)) = restore {
                    agent
                        .call_reopen(a, id.to_string(), Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()))
                        .await
                } else {
                    agent
                        .call_open(a, Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()))
                        .await
                }
            })
            .await??
            .map_err(|e| anyhow::anyhow!("open/recover: {e:?}"))?;
        let id = guest
            .run_concurrent(async |a| agent.session().call_id(a, session).await)
            .await??;
        Ok(Self {
            guest,
            instance,
            session,
            scope,
            id,
        })
    }
    pub async fn attach(&mut self, disk: &Disk, id: &SessionId, namespace: JournalId) -> anyhow::Result<()> {
        self.guest.data_mut().grant_journal_authority(
            JournalAuthority::new(self.scope.clone(), id.clone(), journal(disk).await?, namespace).await?,
        );
        let agent = self.instance.trogonstack_trogonai_agent();
        let session = self.session;
        self.guest
            .run_concurrent(async |a| agent.session().call_attach_journal(a, session).await)
            .await??
            .map_err(|e| anyhow::anyhow!("attach: {e:?}"))?;
        Ok(())
    }
    pub async fn follow_up(&mut self, id: &str, text: &str) -> anyhow::Result<CommandResult> {
        let agent = self.instance.trogonstack_trogonai_agent();
        let session = self.session;
        Ok(self
            .guest
            .run_concurrent(async |a| {
                agent
                    .session()
                    .call_follow_up(a, session, id.into(), text.into(), Vec::new())
                    .await
            })
            .await??)
    }
    pub async fn prompt(&mut self, id: &str, text: &str) -> anyhow::Result<CommandResult> {
        self.prompt_images(id, text, Vec::new()).await
    }
    pub async fn prompt_images(
        &mut self,
        id: &str,
        text: &str,
        images: Vec<EmbeddedImage>,
    ) -> anyhow::Result<CommandResult> {
        let agent = self.instance.trogonstack_trogonai_agent();
        let session = self.session;
        let receipt = self
            .guest
            .run_concurrent(async |a| {
                agent
                    .session()
                    .call_prompt(a, session, id.into(), text.into(), images)
                    .await
            })
            .await??;
        if receipt.disposition != Disposition::Pending {
            return Ok(receipt);
        }
        tokio::time::timeout(
            Duration::from_secs(30),
            self.guest.run_concurrent(async |a| {
                loop {
                    let receipt = agent.session().call_command_status(a, session, id.into()).await?;
                    if receipt.disposition != Disposition::Pending {
                        return Ok::<_, anyhow::Error>(receipt);
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }),
        )
        .await??
    }
}

pub fn image() -> EmbeddedImage {
    EmbeddedImage::Inline(InlineImage {
        media_type: "image/png".into(),
        bytes: trogonai_harness_text::base64::decode(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==",
        )
        .unwrap(),
    })
}

pub async fn current_projection_controls(disk: &Disk, id: &SessionId, drop_images: bool) -> anyhow::Result<()> {
    let backend = disk.backend().await?;
    let saved = backend
        .session_load(&disk.scope(), id.to_string())
        .await
        .map_err(|e| anyhow::anyhow!("load controls: {e:?}"))?
        .expect("canonical record");
    let mut envelope: serde_json::Value = serde_json::from_slice(&saved.value)?;
    if drop_images {
        for image in envelope["images"]
            .as_object_mut()
            .expect("component images")
            .values_mut()
        {
            *image = serde_json::Value::Null;
        }
    }
    backend
        .session_commit(
            &disk.scope(),
            id.to_string(),
            serde_json::to_vec(&envelope)?,
            Some(saved.revision),
        )
        .await
        .map_err(|e| anyhow::anyhow!("commit controls: {e:?}"))?;
    Ok(())
}

pub async fn canonical_state(
    disk: &Disk,
    id: &str,
) -> anyhow::Result<trogonai_harness_session::durable_state::DurableSessionState> {
    let saved = disk
        .backend()
        .await?
        .session_load(&disk.scope(), id.into())
        .await
        .map_err(|e| anyhow::anyhow!("canonical load: {e:?}"))?
        .expect("canonical record");
    let mut state = decode(&saved.value)?;
    let envelope: serde_json::Value = serde_json::from_slice(&saved.value)?;
    if let Some(images) = envelope["images"].as_object() {
        for (digest, image) in images {
            state.component_images.insert(
                digest.clone(),
                if image.is_null() {
                    None
                } else {
                    Some(trogonai_harness_text::base64::decode(
                        image.as_str().expect("canonical image"),
                    )?)
                },
            );
        }
    }
    Ok(state)
}

pub async fn add_canonical_usage(
    disk: &Disk,
    id: &SessionId,
    reply: trogonai_harness_session::reply_usage::ReplyUsage,
) -> anyhow::Result<()> {
    let backend = disk.backend().await?;
    let saved = backend
        .session_load(&disk.scope(), id.to_string())
        .await
        .map_err(|error| anyhow::anyhow!("load canonical usage: {error:?}"))?
        .expect("canonical record");
    let mut state = decode(&saved.value)?;
    assert!(state.reply_usage.record(reply.clone())?);
    state.total_input_tokens += reply.usage.input_tokens.unwrap_or(0);
    state.total_output_tokens += reply.usage.output_tokens.unwrap_or(0);
    let value = encode_stored_state(&saved.value, &state)?;
    backend
        .session_commit(&disk.scope(), id.to_string(), value, Some(saved.revision))
        .await
        .map_err(|error| anyhow::anyhow!("commit canonical usage: {error:?}"))?;
    Ok(())
}

fn encode_stored_state(
    saved: &[u8],
    state: &trogonai_harness_session::durable_state::DurableSessionState,
) -> anyhow::Result<Vec<u8>> {
    let mut envelope: serde_json::Value = serde_json::from_slice(saved)?;
    let encoded = trogonai_harness_session::session_envelope::encode_component_state(state)?;
    if envelope.get("state").and_then(serde_json::Value::as_str).is_some() {
        envelope["state"] = encoded.into();
        Ok(serde_json::to_vec(&envelope)?)
    } else {
        Ok(encoded.into_bytes())
    }
}
