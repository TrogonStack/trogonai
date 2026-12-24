//! Bound configured dispatch shared by native turn compositions.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamProvider};
use trogonai_harness_gateway::{
    ConfiguredModelMetadata, ConfiguredProviderBundle, ConfiguredStreamProvider, ConfiguredStreamTiming,
};
use trogonai_harness_host::{CancelToken, HttpTransport};
use trogonai_harness_types::{Credential, ModelId, ProviderId, SessionId};

/// Selects only a profile-validated definition under the configured identity.
#[must_use]
pub fn bundle(provider: ProviderId, registry: &trogonai_harness_config::Registry) -> Option<ConfiguredProviderBundle> {
    if !matches!(provider, ProviderId::Configured(_)) {
        return None;
    }
    let provider = provider.bind(registry).ok()?;
    registry
        .get(provider.label())
        .map(|definition| trogonai_harness_gateway::bundle(&definition.provider_spec()))
}

/// Missing configured bindings fail closed instead of dispatching through Gateway.
#[must_use]
pub fn stream_provider<T: HttpTransport + Clone + 'static>(
    provider: ProviderId,
    registry: &trogonai_harness_config::Registry,
    transport: T,
    credential: Option<Credential>,
    timing: ConfiguredStreamTiming,
    cancel: CancelToken,
    session: Option<&SessionId>,
) -> Arc<dyn StreamProvider> {
    match bundle(provider, registry) {
        Some(bundle) => {
            let provider = ConfiguredStreamProvider::new(bundle, transport, credential, timing).stopped_by(cancel);
            Arc::new(match session {
                Some(session) => provider.in_session(session),
                None => provider,
            })
        }
        None => Arc::new(UnboundConfiguredProvider),
    }
}

/// What configured providers have said about models their definitions do
/// not describe, remembered for the life of the process.
///
/// A provider is asked about a model once. "It does not know the model" and
/// "it could not be reached" are remembered too, so a long session does not
/// ask again on every prompt.
#[derive(Debug, Clone, Default)]
pub struct ModelDescriptions(Arc<std::sync::Mutex<Memory>>);

/// What has been asked so far.
#[derive(Debug, Default)]
struct Memory {
    /// Each model a provider was asked to describe.
    asked: Vec<Asked>,
    /// Each provider asked for its whole list, and what it said.
    listed: Vec<(ProviderId, Vec<ConfiguredModelMetadata>)>,
}

/// One question put to a provider, and what it said. `None` means it had no
/// description to give.
#[derive(Debug, Clone)]
struct Asked {
    provider: ProviderId,
    model: ModelId,
    answer: Option<ConfiguredModelMetadata>,
}

impl ModelDescriptions {
    /// An empty memory.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// What has been asked so far. A panic elsewhere while it was held
    /// leaves answers that are still true.
    fn memory(&self) -> std::sync::MutexGuard<'_, Memory> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn remembered(&self, provider: ProviderId, model: &ModelId) -> Option<Option<ConfiguredModelMetadata>> {
        self.memory()
            .asked
            .iter()
            .find(|asked| asked.provider.same_authority(provider) && asked.model == *model)
            .map(|asked| asked.answer.clone())
    }

    fn remember(&self, provider: ProviderId, model: &ModelId, answer: Option<ConfiguredModelMetadata>) {
        self.memory().asked.push(Asked {
            provider,
            model: model.clone(),
            answer,
        });
    }

    fn listed(&self, provider: ProviderId) -> Option<Vec<ConfiguredModelMetadata>> {
        self.memory()
            .listed
            .iter()
            .find(|(asked, _)| asked.same_authority(provider))
            .map(|(_, models)| models.clone())
    }

    fn remember_list(&self, provider: ProviderId, models: Vec<ConfiguredModelMetadata>) {
        self.memory().listed.push((provider, models));
    }
}

/// Makes sure the model a turn is about to use is described, asking its
/// provider when the provider's definition says nothing about it.
///
/// A turn reads a model's limits in two places, the capability resolver and
/// the wire encoder, and both are built from the registry. Recording the
/// answer there keeps them in agreement.
///
/// This never fails a turn: a provider that cannot answer leaves the model
/// with the defaults it would have had anyway.
#[allow(clippy::too_many_arguments)]
pub async fn describe_selected_model<T: HttpTransport>(
    registry: &mut trogonai_harness_config::Registry,
    descriptions: &ModelDescriptions,
    provider: ProviderId,
    model: &ModelId,
    transport: &T,
    timing: &ConfiguredStreamTiming,
    credential: Option<&str>,
    cancel: &CancelToken,
) {
    let Some(bundle) = bundle(provider, registry) else {
        return;
    };
    if bundle.spec().model(model.as_str()).is_some() {
        return;
    }
    let provider = bundle.provider_id();
    let answer = match descriptions.remembered(provider, model) {
        Some(answer) => answer,
        None => {
            let answer = bundle
                .describe_model(transport, timing, model.as_str(), credential, cancel)
                .await
                .unwrap_or(None);
            // A cancelled wait says nothing about the model.
            if !cancel.is_cancelled() {
                descriptions.remember(provider, model, answer.clone());
            }
            answer
        }
    };
    if let Some(described) = answer {
        registry.describe_model(provider.label(), &described);
    }
}

/// Makes sure every model a provider serves is described, for a surface that
/// is about to offer a choice of them.
///
/// The provider is asked for its list once. A model its definition already
/// describes keeps that description. Like [`describe_selected_model`], this
/// never fails: a provider that cannot answer leaves the registry as it was.
pub async fn describe_served_models<T: HttpTransport>(
    registry: &mut trogonai_harness_config::Registry,
    descriptions: &ModelDescriptions,
    provider: ProviderId,
    transport: &T,
    timing: &ConfiguredStreamTiming,
    credential: Option<&str>,
    cancel: &CancelToken,
) {
    let Some(bundle) = bundle(provider, registry) else {
        return;
    };
    let provider = bundle.provider_id();
    let models = match descriptions.listed(provider) {
        Some(models) => models,
        None => {
            let models = bundle
                .describe_served_models(transport, timing, credential, cancel)
                .await
                .unwrap_or_default();
            // A cancelled wait says nothing about the provider.
            if !cancel.is_cancelled() {
                descriptions.remember_list(provider, models.clone());
            }
            models
        }
    };
    for described in &models {
        registry.describe_model(provider.label(), described);
    }
}

struct UnboundConfiguredProvider;

/// Configured model metadata cannot inherit another route's model-family claims.
pub struct ConfiguredCapabilities(ConfiguredProviderBundle);

impl ConfiguredCapabilities {
    /// Carries capabilities from the exact validated route binding.
    #[must_use]
    pub fn new(bundle: ConfiguredProviderBundle) -> Self {
        Self(bundle)
    }
}

impl trogonai_harness_gateway::capabilities::CapabilityResolver for ConfiguredCapabilities {
    fn available(&self, model: &ModelId) -> trogonai_harness_gateway::capabilities::Capabilities {
        self.0.lookup_capabilities(model.as_str())
    }

    fn resolve(
        &self,
        model: &ModelId,
    ) -> Result<trogonai_harness_gateway::capabilities::Capabilities, trogonai_harness_gateway::capabilities::Cancelled>
    {
        Ok(self.0.lookup_capabilities(model.as_str()))
    }
}

#[async_trait]
impl StreamProvider for UnboundConfiguredProvider {
    async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
        Err(ProviderError::BadRequest(
            "configured provider binding is unavailable".into(),
        ))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Err(ProviderError::BadRequest(
            "configured provider binding is unavailable".into(),
        ))
    }
}

/// The provider a resumed session goes back to, when it goes back to one.
///
/// A session records the provider it runs on. Resuming returns to it unless a
/// provider was named for this run, the session is already there, or the
/// recorded provider is no longer declared the way the session knew it:
/// binding refuses a definition that changed since, which is a different
/// provider under the same name. Whether a credential for it exists is the
/// caller's to find out.
#[must_use]
pub fn provider_to_resume(
    saved: Option<ProviderId>,
    current: ProviderId,
    named_for_run: bool,
    registry: &trogonai_harness_config::Registry,
) -> Option<ProviderId> {
    let saved = saved?;
    if named_for_run || saved == current {
        return None;
    }
    saved.bind(registry).ok()
}
