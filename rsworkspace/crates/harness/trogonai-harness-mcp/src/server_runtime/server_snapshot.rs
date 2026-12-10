//! Turning everything one server is currently doing into the one row a person
//! or a model reads.

use trogonai_harness_text::TerminalSafe;

use crate::contract::{ConfigScope, ConfigSource, McpTransport, WorkspaceAdmission};
use crate::health::{
    self, AuthenticationState, CapabilityCounts, ConnectionState, ServerSnapshot, SubscriptionObservation,
    SubscriptionState,
};
use crate::model_catalog::{self, ServerSummary};
use crate::server_runtime::server_health::{CatalogMetadata, health_failure_for_state};
use crate::startup_admission;

mod constants;
use constants::{NAME_ECHO_LIMIT, VERSION_ECHO_LIMIT};

/// What the profile says about one server, independent of whether it is
/// connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerConfigFacts {
    /// Which surface configured it.
    pub source: ConfigSource,
    /// How long that configuration is meant to last.
    pub scope: ConfigScope,
    /// Whether the runtime cannot proceed without it.
    pub required: bool,
    /// Whether it is configured on at all.
    pub enabled: bool,
    /// How the runtime talks to it.
    pub transport: McpTransport,
    /// Whether a workspace-scoped server has been trusted to connect.
    pub workspace_admission: Option<WorkspaceAdmission>,
    /// Whether the profile carries credentials for it, in any of the three
    /// forms the configuration accepts.
    pub authentication_configured: bool,
    /// Whether its refusals are answered with a workload authorization grant
    /// rather than by someone signing in.
    pub workload_grant: bool,
}

impl Default for ServerConfigFacts {
    fn default() -> Self {
        Self {
            source: ConfigSource::default(),
            scope: ConfigScope::default(),
            required: false,
            enabled: true,
            transport: McpTransport::default(),
            workspace_admission: None,
            authentication_configured: false,
            workload_grant: false,
        }
    }
}

impl ServerConfigFacts {
    /// How far authentication has got, going by the configuration alone.
    ///
    /// This is the answer before the server has been talked to. It says
    /// credentials exist, not that they work.
    #[must_use]
    pub const fn configured_authentication_state(self) -> AuthenticationState {
        if self.authentication_configured {
            AuthenticationState::Configured
        } else {
            AuthenticationState::None
        }
    }
}

/// What a server has said about itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServerIdentityFacts<'server> {
    /// The name it is configured under.
    pub configured_name: &'server str,
    /// The name it calls itself, once it has said.
    pub negotiated_name: Option<&'server str>,
    /// The version it calls itself, once it has said.
    pub negotiated_version: Option<&'server str>,
    /// The protocol version that was settled on, empty before it is.
    pub negotiated_protocol_version: &'server str,
}

/// Where the connection to one server has actually got to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServerConnectionFacts {
    /// The state the runtime last published.
    pub published: ConnectionState,
    /// Whether the transport process is still alive, for the transports that
    /// have one.
    pub transport_running: Option<bool>,
    /// Whether credentials have been accepted.
    pub credentials_present: bool,
    /// Whether the server is asking for credentials the runtime does not have.
    pub challenge_present: bool,
}

impl ServerConnectionFacts {
    /// The connection state to report, which is the published one corrected by
    /// what the transport is actually doing.
    #[must_use]
    pub const fn observed(self) -> ConnectionState {
        health::observed_connection(self.published, self.transport_running)
    }

    /// How far authentication has got, going by what the server has said.
    ///
    /// What the server said outranks what the profile holds: credentials that
    /// were accepted are worth more than credentials that merely exist, and a
    /// challenge means the configured ones did not work.
    #[must_use]
    pub const fn authentication_state(self, config: ServerConfigFacts) -> AuthenticationState {
        if self.credentials_present {
            return AuthenticationState::Authenticated;
        }
        if self.challenge_present {
            return AuthenticationState::Required;
        }
        config.configured_authentication_state()
    }
}

/// How many of each kind a server offers, and whether that count is known yet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CatalogCount {
    /// Whether the server advertised this capability at all.
    pub advertised: bool,
    /// Whether the catalog has been fetched.
    pub available: bool,
    /// How many entries the fetched catalog holds.
    pub count: usize,
}

impl CatalogCount {
    /// The count to report, which is absent while it is genuinely unknown.
    #[must_use]
    pub const fn reported(self) -> Option<usize> {
        health::capability_count(self.advertised, self.available, self.count)
    }
}

/// What one server's four catalogs currently hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServerCatalogFacts {
    /// The tool catalog. Tools are always advertised.
    pub tools: CatalogCount,
    /// The resource catalog.
    pub resources: CatalogCount,
    /// The resource template catalog.
    pub resource_templates: CatalogCount,
    /// The prompt catalog.
    pub prompts: CatalogCount,
    /// How current each of the four is.
    pub metadata: CatalogMetadata,
    /// Which generation of the catalog these belong to.
    pub generation: u64,
    /// How many connection restarts have failed in a row.
    pub restart_attempts: u8,
    /// When discovery last succeeded.
    pub last_successful_discovery_ms: Option<u64>,
    /// What the change subscription is doing.
    pub subscription: SubscriptionObservation,
    /// Whether the subscription has reported a change nothing has acted on yet.
    pub invalidated: bool,
}

impl ServerCatalogFacts {
    /// How many of each kind to report.
    #[must_use]
    pub const fn counts(&self) -> CapabilityCounts {
        CapabilityCounts {
            tools: self.tools.reported(),
            resources: self.resources.reported(),
            resource_templates: self.resource_templates.reported(),
            prompts: self.prompts.reported(),
        }
    }

    /// What the change subscription's state reads as.
    #[must_use]
    pub const fn subscription_state(&self) -> SubscriptionState {
        health::subscription_state_for(self.subscription)
    }
}

/// Everything needed to write one server's health row.
#[derive(Clone, Copy, Debug, Default)]
pub struct ServerHealthFacts<'server> {
    /// What the server has said about itself.
    pub identity: ServerIdentityFacts<'server>,
    /// What the profile says about it.
    pub config: ServerConfigFacts,
    /// Where its connection has got to.
    pub connection: ServerConnectionFacts,
    /// What its catalogs hold.
    pub catalogs: ServerCatalogFacts,
}

/// Escapes a name or version that a server chose, so a snapshot cannot carry
/// terminal control sequences.
fn echoed(value: &str, limit: usize) -> String {
    TerminalSafe::encode(value.as_bytes(), limit).into_string()
}

impl ServerHealthFacts<'_> {
    /// The health row for a server that has been through discovery.
    #[must_use]
    pub fn snapshot(&self, runtime_generation: u64, captured_at_ms: u64) -> ServerSnapshot {
        let connection = self.connection.observed();
        let authentication = self.connection.authentication_state(self.config);
        ServerSnapshot {
            configured_name: echoed(self.identity.configured_name, NAME_ECHO_LIMIT),
            identity_name: Some(self.identity.configured_name.to_owned()),
            negotiated_name: self
                .identity
                .negotiated_name
                .map(|value| echoed(value, NAME_ECHO_LIMIT)),
            negotiated_version: self
                .identity
                .negotiated_version
                .map(|value| echoed(value, VERSION_ECHO_LIMIT)),
            source: self.config.source,
            scope: self.config.scope,
            workspace_admission: self.config.workspace_admission,
            required: self.config.required,
            transport: self.config.transport,
            protocol_version: if self.identity.negotiated_protocol_version.is_empty() {
                None
            } else {
                Some(echoed(self.identity.negotiated_protocol_version, VERSION_ECHO_LIMIT))
            },
            connection,
            reloading: false,
            authentication,
            counts: self.catalogs.counts(),
            cache_freshness: self
                .catalogs
                .metadata
                .aggregate_cache_freshness(captured_at_ms, self.catalogs.invalidated),
            subscription: self.catalogs.subscription_state(),
            runtime_generation,
            catalog_generation: self.catalogs.generation,
            retry_attempt: self
                .catalogs
                .metadata
                .aggregate_retry_attempt(self.catalogs.restart_attempts),
            retry_in_ms: health::retry_delay(self.catalogs.metadata.aggregate_next_retry(), captured_at_ms),
            last_successful_discovery_ms: self.catalogs.last_successful_discovery_ms,
            failure: health_failure_for_state(
                self.config.required,
                self.config.workload_grant,
                connection,
                authentication,
                self.identity.configured_name,
            ),
        }
    }
}

/// The health row for a server whose connection has not been published yet.
///
/// Nothing has been negotiated and no catalog has been fetched, so the row says
/// only what the profile says plus whether an attempt is currently under way.
#[must_use]
pub fn snapshot_before_discovery_publication(
    configured_name: &str,
    config: ServerConfigFacts,
    runtime_generation: u64,
    discovering: bool,
) -> ServerSnapshot {
    let connection = if config.enabled {
        if discovering {
            ConnectionState::Connecting
        } else {
            ConnectionState::Disconnected
        }
    } else {
        ConnectionState::Disabled
    };
    let authentication = config.configured_authentication_state();
    ServerSnapshot {
        configured_name: echoed(configured_name, NAME_ECHO_LIMIT),
        identity_name: Some(configured_name.to_owned()),
        negotiated_name: None,
        negotiated_version: None,
        source: config.source,
        scope: config.scope,
        workspace_admission: config.workspace_admission,
        required: config.required,
        transport: config.transport,
        protocol_version: None,
        connection,
        reloading: false,
        authentication,
        counts: CapabilityCounts::default(),
        cache_freshness: health::CacheFreshness::Unavailable,
        subscription: SubscriptionState::Unavailable,
        runtime_generation,
        catalog_generation: 0,
        retry_attempt: 0,
        retry_in_ms: None,
        last_successful_discovery_ms: None,
        failure: health_failure_for_state(
            config.required,
            config.workload_grant,
            connection,
            authentication,
            configured_name,
        ),
    }
}

/// What one server looks like to the model rather than to a person.
///
/// The tool count here is not the health row's count: the model is told how
/// many tools it could actually call, so tools the permission rules refuse
/// everywhere are left out. Which tools those are is the caller's business,
/// asked through `tool_visible` rather than reached for, because the rules live
/// above this crate.
pub fn server_model_summary(
    configured_name: &str,
    facts: &ServerHealthFacts<'_>,
    deferred_pending: bool,
    tool_names: &[String],
    tool_visible: impl Fn(&str) -> bool,
) -> ServerSummary {
    let connection = facts.connection.observed();
    let deferred_for_ask = deferred_pending
        && startup_admission::decide(
            facts.config.enabled,
            facts.config.required,
            facts.config.workspace_admission,
            startup_admission::Phase::AskStartup,
        ) == startup_admission::Decision::Deferred;
    let tool_count = (matches!(connection, ConnectionState::Ready) && facts.catalogs.tools.available)
        .then(|| tool_names.iter().filter(|name| tool_visible(name)).count());
    ServerSummary {
        name: configured_name.to_owned(),
        availability: model_catalog::classify_availability(
            connection,
            facts.connection.authentication_state(facts.config),
            deferred_for_ask,
        ),
        tool_count,
    }
}

#[cfg(test)]
mod tests;
