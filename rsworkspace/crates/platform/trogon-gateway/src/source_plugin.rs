//! Source plugin trait.
//!
//! Each gateway-managed webhook source implements `SourcePlugin` so the
//! gateway can iterate sources without duplicating the per-source plumbing
//! in `http.rs` and `streams.rs`. The same plugin owns both provisioning
//! (JetStream streams) and HTTP route mounting for its integrations.
//!
//! Discord is intentionally NOT a `SourcePlugin`: its primary path is a
//! WebSocket gateway runner spawned in `main.rs`, not a webhook receiver.
//! Slack's socket-mode runners are spawned the same way - `SlackPlugin`
//! only mounts integrations that expose a webhook config.

use axum::Router;
use tracing::info;
use trogon_nats::client::RequestClient;
use trogon_nats::jetstream::{ClaimCheckPublisher, JetStreamContext, JetStreamPublisher, ObjectStorePut};
use trogon_secret_store::{SecretStoreError, SecretStoreGet};

use crate::config::{ResolvedConfig, SourceIntegration};
use crate::credential_runtime_projection::RuntimeCredentialResolver;

pub type SourceId = &'static str;

pub trait SourcePlugin: Send + Sync {
    fn id(&self) -> SourceId;

    fn path_prefix(&self) -> String {
        format!("/sources/{}", self.id())
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error>;

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient;
}

pub struct GithubPlugin;
pub struct SlackPlugin;
pub struct TelegramPlugin;
pub struct TwitterPlugin;
pub struct GitlabPlugin;
pub struct IncidentioPlugin;
pub struct LinearPlugin;
pub struct MicrosoftGraphPlugin;
pub struct NotionPlugin;
pub struct SentryPlugin;
pub struct DatadogPlugin;
pub struct ZoomPlugin;
pub struct PlaidPlugin;
pub struct LiveKitPlugin;
pub struct EnroutePlugin;
pub struct WhatsAppPlugin;

pub(crate) struct RuntimeCredentialMounts<G> {
    pub(crate) github: Option<RuntimeCredentialResolver<G>>,
    pub(crate) gitlab: Option<RuntimeCredentialResolver<G>>,
    pub(crate) incidentio: Option<RuntimeCredentialResolver<G>>,
    pub(crate) linear: Option<RuntimeCredentialResolver<G>>,
    pub(crate) microsoft_graph: Option<RuntimeCredentialResolver<G>>,
    pub(crate) sentry: Option<RuntimeCredentialResolver<G>>,
    pub(crate) slack: Option<RuntimeCredentialResolver<G>>,
    pub(crate) telegram: Option<RuntimeCredentialResolver<G>>,
    pub(crate) telegram_registered_credentials: crate::source::telegram::TelegramRegisteredWebhookCredentials,
    pub(crate) twitter: Option<RuntimeCredentialResolver<G>>,
    pub(crate) notion: Option<RuntimeCredentialResolver<G>>,
    pub(crate) plaid: Option<RuntimeCredentialResolver<G>>,
}

impl<G> Default for RuntimeCredentialMounts<G> {
    fn default() -> Self {
        Self {
            github: None,
            gitlab: None,
            incidentio: None,
            linear: None,
            microsoft_graph: None,
            sentry: None,
            slack: None,
            telegram: None,
            telegram_registered_credentials: Default::default(),
            twitter: None,
            notion: None,
            plaid: None,
        }
    }
}

async fn provision_integrations<C, T, F>(
    integrations: &[SourceIntegration<T>],
    source: SourceId,
    client: &C,
    provision_fn: F,
) -> Result<(), C::Error>
where
    C: JetStreamContext,
    F: AsyncFn(&C, &T) -> Result<(), C::Error>,
{
    for integration in integrations {
        provision_fn(client, &integration.config).await?;
        info!(source, integration = integration.id.as_str(), "stream provisioned");
    }
    Ok(())
}

fn mount_integrations<P, S, T, F>(
    integrations: &[SourceIntegration<T>],
    mut app: Router,
    publisher: ClaimCheckPublisher<P, S>,
    source: SourceId,
    path_prefix: &str,
    router_fn: F,
) -> Router
where
    P: JetStreamPublisher,
    S: ObjectStorePut,
    F: Fn(ClaimCheckPublisher<P, S>, &T) -> Router,
{
    for integration in integrations {
        let path = format!("{}/{}", path_prefix, integration.id);
        app = app.nest(&path, router_fn(publisher.clone(), &integration.config));
        let integration_id = integration.id.as_str();
        info!(source, integration = integration_id, path, "mounted source integration");
    }
    app
}

impl SourcePlugin for GithubPlugin {
    fn id(&self) -> SourceId {
        "github"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(&config.github, self.id(), client, crate::source::github::provision).await
    }

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        _requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        mount_integrations(
            &config.github,
            app,
            publisher,
            self.id(),
            &self.path_prefix(),
            |p, cfg| crate::source::github::router(p, cfg),
        )
    }
}

impl GithubPlugin {
    fn mount_runtime<P, S, G>(
        &self,
        mut app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        config: &ResolvedConfig,
        credential_resolver: RuntimeCredentialResolver<G>,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        G: SecretStoreGet<Error = SecretStoreError>,
    {
        for integration in &config.github {
            let path = format!("{}/{}", self.path_prefix(), integration.id);
            app = app.nest(
                &path,
                crate::source::github::runtime_router(
                    publisher.clone(),
                    &integration.config,
                    integration.id.clone(),
                    credential_resolver.clone(),
                ),
            );
            let source = self.id();
            let integration_id = integration.id.as_str();
            info!(source, integration = integration_id, path, "mounted source integration");
        }
        app
    }
}

impl SourcePlugin for SlackPlugin {
    fn id(&self) -> SourceId {
        "slack"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(&config.slack, self.id(), client, crate::source::slack::provision).await
    }

    fn mount<P, S, R>(
        &self,
        mut app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        for integration in &config.slack {
            let Some(webhook) = integration.config.webhook() else {
                continue;
            };
            let path = format!("{}/{}", self.path_prefix(), integration.id);
            app = app.nest(
                &path,
                crate::source::slack::router(publisher.clone(), requester.clone(), &integration.config, webhook),
            );
            let source = self.id();
            let integration_id = integration.id.as_str();
            info!(source, integration = integration_id, path, "mounted source integration");
        }
        app
    }
}

impl SlackPlugin {
    fn mount_runtime<P, S, R, G>(
        &self,
        mut app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        requester: &R,
        config: &ResolvedConfig,
        credential_resolver: RuntimeCredentialResolver<G>,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
        G: SecretStoreGet<Error = SecretStoreError>,
    {
        for integration in &config.slack {
            let Some(webhook) = integration.config.webhook() else {
                continue;
            };
            let path = format!("{}/{}", self.path_prefix(), integration.id);
            app = app.nest(
                &path,
                crate::source::slack::runtime_router(
                    publisher.clone(),
                    requester.clone(),
                    &integration.config,
                    webhook,
                    integration.id.clone(),
                    credential_resolver.clone(),
                ),
            );
            let source = self.id();
            let integration_id = integration.id.as_str();
            info!(source, integration = integration_id, path, "mounted source integration");
        }
        app
    }
}

impl SourcePlugin for TelegramPlugin {
    fn id(&self) -> SourceId {
        "telegram"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(&config.telegram, self.id(), client, crate::source::telegram::provision).await
    }

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        _requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        mount_integrations(
            &config.telegram,
            app,
            publisher,
            self.id(),
            &self.path_prefix(),
            |p, cfg| crate::source::telegram::router(p, cfg),
        )
    }
}

impl TelegramPlugin {
    fn mount_runtime<P, S, G>(
        &self,
        mut app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        config: &ResolvedConfig,
        credential_resolver: RuntimeCredentialResolver<G>,
        registered_credentials: crate::source::telegram::TelegramRegisteredWebhookCredentials,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        G: SecretStoreGet<Error = SecretStoreError>,
    {
        for integration in &config.telegram {
            let path = format!("{}/{}", self.path_prefix(), integration.id);
            app = app.nest(
                &path,
                crate::source::telegram::runtime_router(
                    publisher.clone(),
                    &integration.config,
                    integration.id.clone(),
                    credential_resolver.clone(),
                    registered_credentials.clone(),
                ),
            );
            let source = self.id();
            let integration_id = integration.id.as_str();
            info!(source, integration = integration_id, path, "mounted source integration");
        }
        app
    }
}

impl SourcePlugin for TwitterPlugin {
    fn id(&self) -> SourceId {
        "twitter"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(&config.twitter, self.id(), client, crate::source::twitter::provision).await
    }

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        _requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        mount_integrations(
            &config.twitter,
            app,
            publisher,
            self.id(),
            &self.path_prefix(),
            |p, cfg| crate::source::twitter::router(p, cfg),
        )
    }
}

impl TwitterPlugin {
    fn mount_runtime<P, S, G>(
        &self,
        mut app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        config: &ResolvedConfig,
        credential_resolver: RuntimeCredentialResolver<G>,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        G: SecretStoreGet<Error = SecretStoreError>,
    {
        for integration in &config.twitter {
            let path = format!("{}/{}", self.path_prefix(), integration.id);
            app = app.nest(
                &path,
                crate::source::twitter::runtime_router(
                    publisher.clone(),
                    &integration.config,
                    integration.id.clone(),
                    credential_resolver.clone(),
                ),
            );
            let source = self.id();
            let integration_id = integration.id.as_str();
            info!(source, integration = integration_id, path, "mounted source integration");
        }
        app
    }
}

impl SourcePlugin for GitlabPlugin {
    fn id(&self) -> SourceId {
        "gitlab"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(&config.gitlab, self.id(), client, crate::source::gitlab::provision).await
    }

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        _requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        mount_integrations(
            &config.gitlab,
            app,
            publisher,
            self.id(),
            &self.path_prefix(),
            |p, cfg| crate::source::gitlab::router(p, cfg),
        )
    }
}

impl GitlabPlugin {
    fn mount_runtime<P, S, G>(
        &self,
        mut app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        config: &ResolvedConfig,
        credential_resolver: RuntimeCredentialResolver<G>,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        G: SecretStoreGet<Error = SecretStoreError>,
    {
        for integration in &config.gitlab {
            let path = format!("{}/{}", self.path_prefix(), integration.id);
            app = app.nest(
                &path,
                crate::source::gitlab::runtime_router(
                    publisher.clone(),
                    &integration.config,
                    integration.id.clone(),
                    credential_resolver.clone(),
                ),
            );
            let source = self.id();
            let integration_id = integration.id.as_str();
            info!(source, integration = integration_id, path, "mounted source integration");
        }
        app
    }
}

impl SourcePlugin for IncidentioPlugin {
    fn id(&self) -> SourceId {
        "incidentio"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(
            &config.incidentio,
            self.id(),
            client,
            crate::source::incidentio::provision,
        )
        .await
    }

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        _requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        mount_integrations(
            &config.incidentio,
            app,
            publisher,
            self.id(),
            &self.path_prefix(),
            |p, cfg| crate::source::incidentio::router(p, cfg),
        )
    }
}

impl IncidentioPlugin {
    fn mount_runtime<P, S, G>(
        &self,
        mut app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        config: &ResolvedConfig,
        credential_resolver: RuntimeCredentialResolver<G>,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        G: SecretStoreGet<Error = SecretStoreError>,
    {
        for integration in &config.incidentio {
            let path = format!("{}/{}", self.path_prefix(), integration.id);
            app = app.nest(
                &path,
                crate::source::incidentio::runtime_router(
                    publisher.clone(),
                    &integration.config,
                    integration.id.clone(),
                    credential_resolver.clone(),
                ),
            );
            let source = self.id();
            let integration_id = integration.id.as_str();
            info!(source, integration = integration_id, path, "mounted source integration");
        }
        app
    }
}

impl SourcePlugin for LinearPlugin {
    fn id(&self) -> SourceId {
        "linear"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(&config.linear, self.id(), client, crate::source::linear::provision).await
    }

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        _requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        mount_integrations(
            &config.linear,
            app,
            publisher,
            self.id(),
            &self.path_prefix(),
            |p, cfg| crate::source::linear::router(p, cfg),
        )
    }
}

impl LinearPlugin {
    fn mount_runtime<P, S, G>(
        &self,
        mut app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        config: &ResolvedConfig,
        credential_resolver: RuntimeCredentialResolver<G>,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        G: SecretStoreGet<Error = SecretStoreError>,
    {
        for integration in &config.linear {
            let path = format!("{}/{}", self.path_prefix(), integration.id);
            app = app.nest(
                &path,
                crate::source::linear::runtime_router(
                    publisher.clone(),
                    &integration.config,
                    integration.id.clone(),
                    credential_resolver.clone(),
                ),
            );
            let source = self.id();
            let integration_id = integration.id.as_str();
            info!(source, integration = integration_id, path, "mounted source integration");
        }
        app
    }
}

impl SourcePlugin for MicrosoftGraphPlugin {
    fn id(&self) -> SourceId {
        "microsoft-graph"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(
            &config.microsoft_graph,
            self.id(),
            client,
            crate::source::microsoft_graph::provision,
        )
        .await
    }

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        _requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        mount_integrations(
            &config.microsoft_graph,
            app,
            publisher,
            self.id(),
            &self.path_prefix(),
            |p, cfg| crate::source::microsoft_graph::router(p, cfg),
        )
    }
}

impl MicrosoftGraphPlugin {
    fn mount_runtime<P, S, G>(
        &self,
        mut app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        config: &ResolvedConfig,
        credential_resolver: RuntimeCredentialResolver<G>,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        G: SecretStoreGet<Error = SecretStoreError>,
    {
        for integration in &config.microsoft_graph {
            let path = format!("{}/{}", self.path_prefix(), integration.id);
            app = app.nest(
                &path,
                crate::source::microsoft_graph::runtime_router(
                    publisher.clone(),
                    &integration.config,
                    integration.id.clone(),
                    credential_resolver.clone(),
                ),
            );
            let source = self.id();
            let integration_id = integration.id.as_str();
            info!(source, integration = integration_id, path, "mounted source integration");
        }
        app
    }
}

impl SourcePlugin for NotionPlugin {
    fn id(&self) -> SourceId {
        "notion"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(&config.notion, self.id(), client, crate::source::notion::provision).await
    }

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        _requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        mount_integrations(
            &config.notion,
            app,
            publisher,
            self.id(),
            &self.path_prefix(),
            |p, cfg| crate::source::notion::router(p, cfg),
        )
    }
}

impl NotionPlugin {
    fn mount_runtime<P, S, G>(
        &self,
        mut app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        config: &ResolvedConfig,
        credential_resolver: RuntimeCredentialResolver<G>,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        G: SecretStoreGet<Error = SecretStoreError>,
    {
        for integration in &config.notion {
            let path = format!("{}/{}", self.path_prefix(), integration.id);
            app = app.nest(
                &path,
                crate::source::notion::runtime_router(
                    publisher.clone(),
                    &integration.config,
                    integration.id.clone(),
                    credential_resolver.clone(),
                ),
            );
            let source = self.id();
            let integration_id = integration.id.as_str();
            info!(source, integration = integration_id, path, "mounted source integration");
        }
        app
    }
}

impl SourcePlugin for SentryPlugin {
    fn id(&self) -> SourceId {
        "sentry"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(&config.sentry, self.id(), client, crate::source::sentry::provision).await
    }

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        _requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        mount_integrations(
            &config.sentry,
            app,
            publisher,
            self.id(),
            &self.path_prefix(),
            |p, cfg| crate::source::sentry::router(p, cfg),
        )
    }
}

impl SentryPlugin {
    fn mount_runtime<P, S, G>(
        &self,
        mut app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        config: &ResolvedConfig,
        credential_resolver: RuntimeCredentialResolver<G>,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        G: SecretStoreGet<Error = SecretStoreError>,
    {
        for integration in &config.sentry {
            let path = format!("{}/{}", self.path_prefix(), integration.id);
            app = app.nest(
                &path,
                crate::source::sentry::runtime_router(
                    publisher.clone(),
                    &integration.config,
                    integration.id.clone(),
                    credential_resolver.clone(),
                ),
            );
            let source = self.id();
            let integration_id = integration.id.as_str();
            info!(source, integration = integration_id, path, "mounted source integration");
        }
        app
    }
}

impl SourcePlugin for DatadogPlugin {
    fn id(&self) -> SourceId {
        "datadog"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(&config.datadog, self.id(), client, crate::source::datadog::provision).await
    }

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        _requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        mount_integrations(
            &config.datadog,
            app,
            publisher,
            self.id(),
            &self.path_prefix(),
            |p, cfg| crate::source::datadog::router(p, cfg),
        )
    }
}

impl SourcePlugin for ZoomPlugin {
    fn id(&self) -> SourceId {
        "zoom"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(&config.zoom, self.id(), client, crate::source::zoom::provision).await
    }

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        _requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        mount_integrations(
            &config.zoom,
            app,
            publisher,
            self.id(),
            &self.path_prefix(),
            |p, cfg| crate::source::zoom::router(p, cfg),
        )
    }
}

impl SourcePlugin for LiveKitPlugin {
    fn id(&self) -> SourceId {
        "livekit"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(&config.livekit, self.id(), client, crate::source::livekit::provision).await
    }

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        _requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        mount_integrations(
            &config.livekit,
            app,
            publisher,
            self.id(),
            &self.path_prefix(),
            |p, cfg| crate::source::livekit::router(p, cfg),
        )
    }
}

impl SourcePlugin for EnroutePlugin {
    fn id(&self) -> SourceId {
        "enroute"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(&config.enroute, self.id(), client, crate::source::enroute::provision).await
    }

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        _requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        mount_integrations(
            &config.enroute,
            app,
            publisher,
            self.id(),
            &self.path_prefix(),
            |p, cfg| crate::source::enroute::router(p, cfg),
        )
    }
}

impl SourcePlugin for PlaidPlugin {
    fn id(&self) -> SourceId {
        "plaid"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(&config.plaid, self.id(), client, crate::source::plaid::provision).await
    }

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        _requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        mount_integrations(
            &config.plaid,
            app,
            publisher,
            self.id(),
            &self.path_prefix(),
            |p, cfg| crate::source::plaid::router(p, cfg),
        )
    }
}

impl PlaidPlugin {
    fn mount_runtime<P, S, G>(
        &self,
        mut app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        config: &ResolvedConfig,
        credential_resolver: RuntimeCredentialResolver<G>,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        G: SecretStoreGet<Error = SecretStoreError>,
    {
        for integration in &config.plaid {
            let path = format!("{}/{}", self.path_prefix(), integration.id);
            app = app.nest(
                &path,
                crate::source::plaid::runtime_router(
                    publisher.clone(),
                    &integration.config,
                    integration.id.clone(),
                    credential_resolver.clone(),
                ),
            );
            let source = self.id();
            let integration_id = integration.id.as_str();
            info!(source, integration = integration_id, path, "mounted source integration");
        }
        app
    }
}

impl SourcePlugin for WhatsAppPlugin {
    fn id(&self) -> SourceId {
        "whatsapp"
    }

    async fn provision<C: JetStreamContext>(&self, client: &C, config: &ResolvedConfig) -> Result<(), C::Error> {
        provision_integrations(&config.whatsapp, self.id(), client, crate::source::whatsapp::provision).await
    }

    fn mount<P, S, R>(
        &self,
        app: Router,
        publisher: ClaimCheckPublisher<P, S>,
        _requester: &R,
        config: &ResolvedConfig,
    ) -> Router
    where
        P: JetStreamPublisher,
        S: ObjectStorePut,
        R: RequestClient,
    {
        mount_integrations(
            &config.whatsapp,
            app,
            publisher,
            self.id(),
            &self.path_prefix(),
            crate::source::whatsapp::router,
        )
    }
}

/// Provision JetStream streams for every webhook source. Discord is provisioned separately by the caller.
pub async fn provision_webhook_sources<C: JetStreamContext>(
    client: &C,
    config: &ResolvedConfig,
) -> Result<(), C::Error> {
    GithubPlugin.provision(client, config).await?;
    SlackPlugin.provision(client, config).await?;
    TelegramPlugin.provision(client, config).await?;
    TwitterPlugin.provision(client, config).await?;
    GitlabPlugin.provision(client, config).await?;
    IncidentioPlugin.provision(client, config).await?;
    LinearPlugin.provision(client, config).await?;
    MicrosoftGraphPlugin.provision(client, config).await?;
    NotionPlugin.provision(client, config).await?;
    SentryPlugin.provision(client, config).await?;
    DatadogPlugin.provision(client, config).await?;
    ZoomPlugin.provision(client, config).await?;
    LiveKitPlugin.provision(client, config).await?;
    EnroutePlugin.provision(client, config).await?;
    PlaidPlugin.provision(client, config).await?;
    WhatsAppPlugin.provision(client, config).await?;
    Ok(())
}

/// Mount HTTP routes for every webhook source.
pub fn mount_webhook_sources<P, S, R>(
    mut app: Router,
    publisher: ClaimCheckPublisher<P, S>,
    requester: &R,
    config: &ResolvedConfig,
) -> Router
where
    P: JetStreamPublisher,
    S: ObjectStorePut,
    R: RequestClient,
{
    app = GithubPlugin.mount(app, publisher.clone(), requester, config);
    app = SlackPlugin.mount(app, publisher.clone(), requester, config);
    app = TelegramPlugin.mount(app, publisher.clone(), requester, config);
    app = TwitterPlugin.mount(app, publisher.clone(), requester, config);
    app = GitlabPlugin.mount(app, publisher.clone(), requester, config);
    app = IncidentioPlugin.mount(app, publisher.clone(), requester, config);
    app = LinearPlugin.mount(app, publisher.clone(), requester, config);
    app = MicrosoftGraphPlugin.mount(app, publisher.clone(), requester, config);
    app = NotionPlugin.mount(app, publisher.clone(), requester, config);
    app = SentryPlugin.mount(app, publisher.clone(), requester, config);
    app = DatadogPlugin.mount(app, publisher.clone(), requester, config);
    app = ZoomPlugin.mount(app, publisher.clone(), requester, config);
    app = LiveKitPlugin.mount(app, publisher.clone(), requester, config);
    app = EnroutePlugin.mount(app, publisher.clone(), requester, config);
    app = WhatsAppPlugin.mount(app, publisher.clone(), requester, config);
    PlaidPlugin.mount(app, publisher, requester, config)
}

pub(crate) fn mount_webhook_sources_with_runtime_credentials<P, S, R, G>(
    mut app: Router,
    publisher: ClaimCheckPublisher<P, S>,
    requester: &R,
    config: &ResolvedConfig,
    runtime_credentials: RuntimeCredentialMounts<G>,
) -> Router
where
    P: JetStreamPublisher,
    S: ObjectStorePut,
    R: RequestClient,
    G: SecretStoreGet<Error = SecretStoreError>,
{
    app = match runtime_credentials.github {
        Some(github_credentials) => GithubPlugin.mount_runtime(app, publisher.clone(), config, github_credentials),
        None => GithubPlugin.mount(app, publisher.clone(), requester, config),
    };
    app = match runtime_credentials.slack {
        Some(slack_credentials) => {
            SlackPlugin.mount_runtime(app, publisher.clone(), requester, config, slack_credentials)
        }
        None => SlackPlugin.mount(app, publisher.clone(), requester, config),
    };
    app = match runtime_credentials.telegram {
        Some(telegram_credentials) => TelegramPlugin.mount_runtime(
            app,
            publisher.clone(),
            config,
            telegram_credentials,
            runtime_credentials.telegram_registered_credentials,
        ),
        None => TelegramPlugin.mount(app, publisher.clone(), requester, config),
    };
    app = match runtime_credentials.twitter {
        Some(twitter_credentials) => TwitterPlugin.mount_runtime(app, publisher.clone(), config, twitter_credentials),
        None => TwitterPlugin.mount(app, publisher.clone(), requester, config),
    };
    app = match runtime_credentials.gitlab {
        Some(gitlab_credentials) => GitlabPlugin.mount_runtime(app, publisher.clone(), config, gitlab_credentials),
        None => GitlabPlugin.mount(app, publisher.clone(), requester, config),
    };
    app = match runtime_credentials.incidentio {
        Some(incidentio_credentials) => {
            IncidentioPlugin.mount_runtime(app, publisher.clone(), config, incidentio_credentials)
        }
        None => IncidentioPlugin.mount(app, publisher.clone(), requester, config),
    };
    app = match runtime_credentials.linear {
        Some(linear_credentials) => LinearPlugin.mount_runtime(app, publisher.clone(), config, linear_credentials),
        None => LinearPlugin.mount(app, publisher.clone(), requester, config),
    };
    app = match runtime_credentials.microsoft_graph {
        Some(microsoft_graph_credentials) => {
            MicrosoftGraphPlugin.mount_runtime(app, publisher.clone(), config, microsoft_graph_credentials)
        }
        None => MicrosoftGraphPlugin.mount(app, publisher.clone(), requester, config),
    };
    app = match runtime_credentials.notion {
        Some(notion_credentials) => NotionPlugin.mount_runtime(app, publisher.clone(), config, notion_credentials),
        None => NotionPlugin.mount(app, publisher.clone(), requester, config),
    };
    app = match runtime_credentials.sentry {
        Some(sentry_credentials) => SentryPlugin.mount_runtime(app, publisher.clone(), config, sentry_credentials),
        None => SentryPlugin.mount(app, publisher.clone(), requester, config),
    };
    app = DatadogPlugin.mount(app, publisher.clone(), requester, config);
    app = ZoomPlugin.mount(app, publisher.clone(), requester, config);
    app = LiveKitPlugin.mount(app, publisher.clone(), requester, config);
    app = EnroutePlugin.mount(app, publisher.clone(), requester, config);
    app = WhatsAppPlugin.mount(app, publisher.clone(), requester, config);
    match runtime_credentials.plaid {
        Some(plaid_credentials) => PlaidPlugin.mount_runtime(app, publisher, config, plaid_credentials),
        None => PlaidPlugin.mount(app, publisher, requester, config),
    }
}
