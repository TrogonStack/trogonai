use super::*;
use futures_executor::block_on;
use std::sync::atomic::{AtomicUsize, Ordering};
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::memory::{MemoryJournalStore, OfflineTransport};
use trogonai_harness_types::{CredentialSource, FinishReason, ProviderCompletion, ProviderId};

struct Model {
    hold: bool,
    requests: AtomicUsize,
}

#[async_trait::async_trait]
impl StreamProvider for Model {
    async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        if self.hold {
            return std::future::pending().await;
        }
        Ok(Box::pin(futures_util::stream::iter([Ok(StreamEvent::Finished(
            Box::new(ProviderCompletion {
                finish_reason: Some(FinishReason::Stop),
                content: Some("done".to_owned()),
                ..ProviderCompletion::default()
            }),
        ))])))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn runtime(
    model: Arc<Model>,
    provider: ProviderId,
    source: Option<CredentialSource>,
    account: Option<&str>,
) -> SessionRuntime<OfflineTransport> {
    let runtime = tests::runtime_with_handler(Rc::new(crate::prompt::handle_prompt::AcpPromptHandler));
    {
        let mut state = block_on(runtime.state.lock());
        state.connection.borrow_mut().workspace_root = Some(runtime.active.settings().workspace_root.clone());
        Rc::get_mut(&mut state.cfg).unwrap().stream_provider = Some(model);
    }
    {
        let mut settings = runtime.active.settings_mut();
        settings.provider = provider;
        settings.credential_source = source;
        settings.account_id = account.map(str::to_owned);
    }
    runtime
}

struct Binding(u8);

impl trogonai_harness_types::provider::ConfiguredProviderRegistry for Binding {
    fn binding_identity(&self, _: &str) -> Option<[u8; 32]> {
        Some([self.0; 32])
    }
}

fn configured(binding: u8) -> ProviderId {
    ProviderId::parse("fixture-route")
        .unwrap()
        .bind(&Binding(binding))
        .unwrap()
}

fn check_journal_resume(
    captured: (ProviderId, Option<CredentialSource>, Option<&str>),
    current: (ProviderId, Option<CredentialSource>, Option<&str>),
    fresh_host: bool,
    accepted: bool,
) {
    let store = Arc::new(MemoryJournalStore::default());
    let id = JournalId::new("authority-recovery").unwrap();
    let first_model = Arc::new(Model {
        hold: true,
        requests: AtomicUsize::new(0),
    });
    let first = runtime(first_model.clone(), captured.0, captured.1, captured.2);
    block_on(first.attach_journal(store.clone(), id.clone())).unwrap();
    let (_, task) = block_on(first.prompt("original", "continue this turn", &[]));
    let mut task = task.unwrap();
    let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(task.as_mut().poll(&mut context).is_pending());
    assert_eq!(first_model.requests.load(Ordering::SeqCst), 1);
    assert!(block_on(first.journal_state()).unwrap().open_turn().is_some());
    drop(task);
    drop(first);

    let model = Arc::new(Model {
        hold: false,
        requests: AtomicUsize::new(0),
    });
    let restored = runtime(model.clone(), current.0, current.1, current.2);
    block_on(restored.attach_journal(store, id)).unwrap();
    let (_, task) = if fresh_host {
        block_on(restored.resume_in_fresh_host("resume"))
    } else {
        block_on(restored.resume("resume"))
    };
    block_on(task.unwrap());
    let result = restored.result("resume");
    if accepted {
        assert_eq!(result.disposition, Disposition::Accepted, "{result:?}");
        assert_eq!(model.requests.load(Ordering::SeqCst), 1);
    } else {
        assert_eq!(
            model.requests.load(Ordering::SeqCst),
            0,
            "a mismatched authority reached the provider: {result:?}"
        );
        assert_eq!(result.disposition, Disposition::Rejected, "{result:?}");
        assert!(
            result
                .message
                .unwrap()
                .contains("captured provider, model, and credential authority")
        );
    }
}

#[test]
fn journal_recovery_rejects_a_changed_configured_binding_before_provider_work() {
    for fresh in [false, true] {
        check_journal_resume(
            (configured(1), Some(CredentialSource::Configured), None),
            (configured(2), Some(CredentialSource::Configured), None),
            fresh,
            false,
        );
    }
}

#[test]
fn journal_recovery_rejects_a_changed_credential_source_before_provider_work() {
    check_journal_resume(
        (ProviderId::Gateway, Some(CredentialSource::AiGatewayApiKey), None),
        (ProviderId::Gateway, Some(CredentialSource::StoredKey), None),
        false,
        false,
    );
}

#[test]
fn journal_recovery_rejects_a_changed_subscription_account_before_provider_work() {
    check_journal_resume(
        (
            ProviderId::Codex,
            Some(CredentialSource::ChatgptSubscription),
            Some("account-one"),
        ),
        (
            ProviderId::Codex,
            Some(CredentialSource::ChatgptSubscription),
            Some("account-two"),
        ),
        false,
        false,
    );
}

#[test]
fn journal_recovery_preserves_matching_captured_authority() {
    for fresh in [false, true] {
        check_journal_resume(
            (configured(1), Some(CredentialSource::Configured), None),
            (configured(1), Some(CredentialSource::Configured), None),
            fresh,
            true,
        );
    }
}

#[test]
fn journal_recovery_rejects_missing_captured_credential_authority_before_provider_work() {
    check_journal_resume(
        (ProviderId::Gateway, None, None),
        (ProviderId::Gateway, Some(CredentialSource::AiGatewayApiKey), None),
        false,
        false,
    );
}
