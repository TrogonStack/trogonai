//! What every configured MCP server is doing right now, and how to say it.
//!
//! A snapshot deliberately carries no configuration. Nothing that goes into it
//! can name a header, a credential or a URL, so a health listing is safe to
//! show and safe to paste into a bug report.

use std::fmt::Write as _;

use trogonai_harness_text::TerminalSafe;

use crate::contract::{ConfigScope, ConfigSource, McpTransport, ProfileConfigDiagnostic, WorkspaceAdmission};

mod constants;
use constants::{MAX_PENDING_SUMMARY_NAMES, PENDING_NAME_ECHO_LIMIT, WRITE_CANNOT_FAIL};

/// Where a connection has got to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ConnectionState {
    /// Configured, but nothing has been attempted.
    #[default]
    Disconnected,
    /// Configured off.
    Disabled,
    /// An attempt is under way.
    Connecting,
    /// Connected and usable.
    Ready,
    /// The attempt did not work.
    Failed,
}

impl ConnectionState {
    /// The name this state is written as wherever it is shown.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Disconnected => "disconnected",
            Self::Disabled => "disabled",
            Self::Connecting => "connecting",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }
}

/// Reconciles what was published about a connection with what its transport is
/// actually doing.
///
/// A connection published as ready whose transport has stopped is a failed
/// connection, whatever the last publication said. When nothing is known about
/// the transport the published state stands, because absence of evidence is not
/// evidence that a working connection has died.
#[must_use]
pub const fn observed_connection(published: ConnectionState, transport_running: Option<bool>) -> ConnectionState {
    if matches!(published, ConnectionState::Ready) && matches!(transport_running, Some(false)) {
        return ConnectionState::Failed;
    }
    published
}

/// How long is left before the next retry, from the moment the snapshot was
/// captured.
///
/// A retry already due reads as zero rather than as a negative wait, so a
/// snapshot taken slightly late never shows a countdown running backwards.
#[must_use]
pub const fn retry_delay(retry_at_ms: Option<u64>, captured_at_ms: u64) -> Option<u64> {
    match retry_at_ms {
        Some(retry_at) => Some(retry_at.saturating_sub(captured_at_ms)),
        None => None,
    }
}

/// How far a server has got with authentication.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AuthenticationState {
    /// The server needs none.
    #[default]
    None,
    /// Credentials are configured but have not been used yet.
    Configured,
    /// The server accepted them.
    Authenticated,
    /// The server is asking for credentials the runtime does not have.
    Required,
}

impl AuthenticationState {
    /// The name this state is written as wherever it is shown.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Configured => "configured",
            Self::Authenticated => "authenticated",
            Self::Required => "required",
        }
    }
}

/// What a configured server is, as every surface that shows it reports it.
///
/// Surfaces derive this instead of reading the connection and authentication
/// on their own, so a server never reads as ready in one place and as needing
/// authentication in another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ServerStatus {
    /// Configured off.
    Disabled,
    /// An attempt is under way.
    Connecting,
    /// Connected and usable.
    Ready,
    /// Waiting on somebody to authenticate.
    NeedsAuth,
    /// The attempt did not work.
    Failed,
    /// Not connected and not going to be on its own.
    Unavailable,
    /// Not connected, and connected when something asks for it.
    OnDemand,
}

impl ServerStatus {
    /// Classifies a server from its connection and authentication.
    ///
    /// A server switched off needs enabling before anything else, so that comes
    /// first. A server asking for credentials needs them however its last
    /// connection attempt ended, so that comes before the connection.
    #[must_use]
    pub const fn classify(connection: ConnectionState, authentication: AuthenticationState, on_demand: bool) -> Self {
        match (connection, authentication) {
            (ConnectionState::Disabled, _) => Self::Disabled,
            (_, AuthenticationState::Required) => Self::NeedsAuth,
            (ConnectionState::Connecting, _) => Self::Connecting,
            (ConnectionState::Ready, _) => Self::Ready,
            (ConnectionState::Failed, _) => Self::Failed,
            (ConnectionState::Disconnected, _) if on_demand => Self::OnDemand,
            (ConnectionState::Disconnected, _) => Self::Unavailable,
        }
    }

    /// The name this status is written as wherever it is shown.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Connecting => "connecting",
            Self::Ready => "ready",
            Self::NeedsAuth => "needs_auth",
            Self::Failed => "failed",
            Self::Unavailable => "unavailable",
            Self::OnDemand => "on_demand",
        }
    }
}

/// How much the cached view of a server can be trusted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CacheFreshness {
    /// There is nothing cached.
    #[default]
    Unavailable,
    /// Cached and current.
    Fresh,
    /// Cached and past its lifetime.
    Stale,
    /// A refresh is under way.
    Refreshing,
    /// The last refresh failed.
    FailedRefresh,
}

impl CacheFreshness {
    /// The name this freshness is written as wherever it is shown.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Fresh => "fresh",
            Self::Stale => "stale",
            Self::Refreshing => "refreshing",
            Self::FailedRefresh => "failed_refresh",
        }
    }
}

/// Where a change subscription has got to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SubscriptionState {
    /// There is no subscription.
    #[default]
    Unavailable,
    /// Opened, waiting to be acknowledged.
    Starting,
    /// Open and delivering.
    Active,
    /// The server cannot subscribe on what it was asked for.
    Unsupported,
    /// It was open and is not any more.
    Stopped,
}

impl SubscriptionState {
    /// The name this state is written as wherever it is shown.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Starting => "starting",
            Self::Active => "active",
            Self::Unsupported => "unsupported",
            Self::Stopped => "stopped",
        }
    }
}

/// How much of each kind a server offers.
///
/// A count of `None` means the answer is not known yet, which is a different
/// thing from a count of zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CapabilityCounts {
    /// How many tools.
    pub tools: Option<usize>,
    /// How many resources.
    pub resources: Option<usize>,
    /// How many resource templates.
    pub resource_templates: Option<usize>,
    /// How many prompts.
    pub prompts: Option<usize>,
}

/// Reads one capability count out of what is known about it.
///
/// A capability the server never advertised has zero of whatever it is, which
/// is knowledge. A capability it advertised but has not been asked about yet
/// has an unknown count, which is not, and showing it as zero would be a lie
/// that only resolves itself the first time somebody uses it.
#[must_use]
pub const fn capability_count(advertised: bool, loaded: bool, count: usize) -> Option<usize> {
    if !advertised {
        return Some(0);
    }
    if loaded { Some(count) } else { None }
}

/// What is known about a subscription, before it is turned into a state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SubscriptionObservation {
    /// Whether there is a subscription at all.
    pub present: bool,
    /// Whether the server said it cannot honour it.
    pub unsupported: bool,
    /// Whether it has ended.
    pub finished: bool,
    /// Whether this protocol expects an acknowledgement before delivery.
    pub requires_acknowledgement: bool,
    /// Whether that acknowledgement arrived.
    pub acknowledged: bool,
}

/// Turns what is known about a subscription into the state to show for it.
///
/// A protocol that expects no acknowledgement is active as soon as it exists,
/// which is why the acknowledgement is only waited on where it is owed.
#[must_use]
pub const fn subscription_state_for(observation: SubscriptionObservation) -> SubscriptionState {
    if !observation.present {
        return SubscriptionState::Unavailable;
    }
    if observation.unsupported {
        return SubscriptionState::Unsupported;
    }
    if observation.finished {
        return SubscriptionState::Stopped;
    }
    if !observation.requires_acknowledgement || observation.acknowledged {
        return SubscriptionState::Active;
    }
    SubscriptionState::Starting
}

/// One project configuration problem worth showing beside live health.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigurationIssue {
    /// What went wrong, in words a person can act on.
    pub message: String,
}

/// Everything shown about one configured server before anything has connected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfiguredServerSnapshot {
    /// The name it is configured under.
    pub configured_name: String,
    /// Which surface configured it.
    pub source: ConfigSource,
    /// How long that configuration is meant to last.
    pub scope: ConfigScope,
    /// Whether a workspace-scoped server has been trusted to connect.
    pub workspace_admission: Option<WorkspaceAdmission>,
    /// Whether the runtime cannot proceed without it.
    pub required: bool,
    /// How the runtime talks to it.
    pub transport: McpTransport,
}

/// Every configured server and every parse problem, without live connection
/// state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalConfigSnapshot {
    /// One entry per configured server.
    pub servers: Vec<ConfiguredServerSnapshot>,
    /// Problems found while reading project configuration.
    pub configuration_issues: Vec<ConfigurationIssue>,
}

/// What is configured locally, and whether reading it succeeded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalConfigInspection {
    /// Whether the profile on disk deserves a warning.
    pub profile_diagnostic: ProfileConfigDiagnostic,
    /// The configured servers and any parse problems.
    pub snapshot: LocalConfigSnapshot,
    /// What went wrong while reading configuration, when the listing is partial.
    pub inspection_error: Option<String>,
}

/// Returns an empty inspection when local configuration cannot be read here.
#[must_use]
pub fn inspect_local_config_unavailable(_workspace_root: &str) -> LocalConfigInspection {
    LocalConfigInspection {
        profile_diagnostic: ProfileConfigDiagnostic::Clear,
        snapshot: LocalConfigSnapshot::default(),
        inspection_error: None,
    }
}

/// Everything shown about one server, captured at one instant.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerSnapshot {
    /// The name it is configured under.
    pub configured_name: String,
    /// The configured identity this snapshot was taken from.
    pub identity_name: Option<String>,
    /// The name the server calls itself, once it has said.
    pub negotiated_name: Option<String>,
    /// The version the server calls itself, once it has said.
    pub negotiated_version: Option<String>,
    /// Which surface configured it.
    pub source: ConfigSource,
    /// How long that configuration is meant to last.
    pub scope: ConfigScope,
    /// Whether a workspace-scoped server has been trusted to connect.
    pub workspace_admission: Option<WorkspaceAdmission>,
    /// Whether the runtime cannot proceed without it.
    pub required: bool,
    /// How the runtime talks to it.
    pub transport: McpTransport,
    /// The protocol version that was negotiated.
    pub protocol_version: Option<String>,
    /// Where the connection has got to.
    pub connection: ConnectionState,
    /// Whether a configuration reload is in flight for this server.
    pub reloading: bool,
    /// Where authentication has got to.
    pub authentication: AuthenticationState,
    /// How much of each kind it offers.
    pub counts: CapabilityCounts,
    /// How much the cached view can be trusted.
    pub cache_freshness: CacheFreshness,
    /// Where its change subscription has got to.
    pub subscription: SubscriptionState,
    /// Which generation of the runtime this belongs to.
    pub runtime_generation: u64,
    /// Which generation of the catalog this belongs to.
    pub catalog_generation: u64,
    /// How many connection attempts have failed in a row.
    pub retry_attempt: u8,
    /// How long until the next attempt.
    pub retry_in_ms: Option<u64>,
    /// When discovery last succeeded.
    pub last_successful_discovery_ms: Option<u64>,
    /// What went wrong, in words a person can act on.
    pub failure: Option<String>,
}

impl ServerSnapshot {
    /// The configured identity this snapshot belongs to.
    #[must_use]
    pub fn identity(&self) -> &str {
        self.identity_name.as_deref().unwrap_or(self.configured_name.as_str())
    }

    /// What this server is, as every surface reports it.
    #[must_use]
    pub const fn status(&self) -> ServerStatus {
        ServerStatus::classify(self.connection, self.authentication, false)
    }
}

/// Every server, captured at one instant.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// When the capture happened.
    pub captured_at_ms: u64,
    /// One entry per configured server.
    pub servers: Vec<ServerSnapshot>,
    /// Problems found while reading project configuration.
    pub configuration_issues: Vec<ConfigurationIssue>,
}

/// Whether two snapshots describe the same health state.
///
/// Capture time is ignored, because the question is whether anything worth
/// publishing changed rather than when the reading happened.
#[must_use]
pub fn same_state(left: &Snapshot, right: &Snapshot) -> bool {
    if left.servers.len() != right.servers.len() || left.configuration_issues.len() != right.configuration_issues.len()
    {
        return false;
    }
    for (left_issue, right_issue) in left.configuration_issues.iter().zip(&right.configuration_issues) {
        if left_issue.message != right_issue.message {
            return false;
        }
    }
    for (left_server, right_server) in left.servers.iter().zip(&right.servers) {
        let left_text = [
            Some(left_server.identity()),
            Some(left_server.configured_name.as_str()),
            left_server.negotiated_name.as_deref(),
            left_server.negotiated_version.as_deref(),
            left_server.protocol_version.as_deref(),
            left_server.failure.as_deref(),
        ];
        let right_text = [
            Some(right_server.identity()),
            Some(right_server.configured_name.as_str()),
            right_server.negotiated_name.as_deref(),
            right_server.negotiated_version.as_deref(),
            right_server.protocol_version.as_deref(),
            right_server.failure.as_deref(),
        ];
        for (left, right) in left_text.into_iter().zip(right_text) {
            if left != right {
                return false;
            }
        }
        if left_server.source != right_server.source
            || left_server.scope != right_server.scope
            || left_server.workspace_admission != right_server.workspace_admission
            || left_server.required != right_server.required
            || left_server.transport != right_server.transport
            || left_server.connection != right_server.connection
            || left_server.reloading != right_server.reloading
            || left_server.authentication != right_server.authentication
            || left_server.counts != right_server.counts
            || left_server.cache_freshness != right_server.cache_freshness
            || left_server.subscription != right_server.subscription
            || left_server.runtime_generation != right_server.runtime_generation
            || left_server.catalog_generation != right_server.catalog_generation
            || left_server.retry_attempt != right_server.retry_attempt
            || left_server.retry_in_ms != right_server.retry_in_ms
            || left_server.last_successful_discovery_ms != right_server.last_successful_discovery_ms
        {
            return false;
        }
    }
    true
}

/// Whether the runtime can start on the servers it has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StartupDecision {
    /// Everything that was asked for is there.
    Ready,
    /// Something optional is missing.
    Degraded,
    /// Something required is missing.
    Blocked,
}

/// Decides whether the runtime can start on the servers it has.
///
/// A required server that is anything other than ready blocks, including one
/// that is merely disabled: a server somebody marked required and then turned
/// off is a configuration that cannot be satisfied, and starting anyway would
/// quietly ignore what they asked for.
#[must_use]
pub fn startup_decision(servers: &[ServerSnapshot]) -> StartupDecision {
    let mut degraded = false;
    for server in servers {
        match server.status() {
            ServerStatus::Ready => continue,
            ServerStatus::Disabled if !server.required => continue,
            _ => {}
        }
        if server.required {
            return StartupDecision::Blocked;
        }
        degraded = true;
    }
    if degraded {
        StartupDecision::Degraded
    } else {
        StartupDecision::Ready
    }
}

/// Whether these servers leave anything worth publishing.
#[must_use]
pub fn publish_candidate(servers: &[ServerSnapshot]) -> bool {
    publish_candidate_for_decision(startup_decision(servers))
}

/// Whether a startup decision leaves anything worth publishing.
#[must_use]
pub const fn publish_candidate_for_decision(decision: StartupDecision) -> bool {
    !matches!(decision, StartupDecision::Blocked)
}

/// Renders the full health listing.
#[must_use]
pub fn render(snapshot: &Snapshot) -> String {
    if snapshot.servers.is_empty() && snapshot.configuration_issues.is_empty() {
        return "No MCP servers configured.\n".to_owned();
    }
    let mut out = String::new();
    if !snapshot.servers.is_empty() {
        writeln!(
            out,
            "MCP health ({} {}):",
            snapshot.servers.len(),
            server_word(snapshot.servers.len())
        )
        .expect(WRITE_CANNOT_FAIL);
    }
    for server in &snapshot.servers {
        writeln!(
            out,
            "  {} source={} scope={} policy={} transport={} state={} auth={} status={}",
            server.configured_name,
            server.source.label(),
            server.scope.label(),
            if server.required { "required" } else { "optional" },
            server.transport.label(),
            server.connection.label(),
            server.authentication.label(),
            server.status().label(),
        )
        .expect(WRITE_CANNOT_FAIL);
        if let Some(admission) = server.workspace_admission {
            writeln!(out, "    admission={}", admission.label()).expect(WRITE_CANNOT_FAIL);
        }
        writeln!(
            out,
            "    negotiated_name={} negotiated_version={} protocol={}",
            unavailable(server.negotiated_name.as_deref()),
            unavailable(server.negotiated_version.as_deref()),
            unavailable(server.protocol_version.as_deref()),
        )
        .expect(WRITE_CANNOT_FAIL);
        out.push_str("    tools=");
        write_optional_count(&mut out, server.counts.tools);
        out.push_str(" resources=");
        write_optional_count(&mut out, server.counts.resources);
        out.push_str(" templates=");
        write_optional_count(&mut out, server.counts.resource_templates);
        out.push_str(" prompts=");
        write_optional_count(&mut out, server.counts.prompts);
        writeln!(
            out,
            " cache={} subscription={}",
            server.cache_freshness.label(),
            server.subscription.label(),
        )
        .expect(WRITE_CANNOT_FAIL);
        write!(out, "    retry_attempt={} retry_in_ms=", server.retry_attempt).expect(WRITE_CANNOT_FAIL);
        match server.retry_in_ms {
            Some(value) => write!(out, "{value}").expect(WRITE_CANNOT_FAIL),
            None => out.push_str("none"),
        }
        writeln!(
            out,
            " discovery={}",
            if server.last_successful_discovery_ms.is_none() {
                "pending"
            } else {
                "completed"
            },
        )
        .expect(WRITE_CANNOT_FAIL);
        if let Some(failure) = &server.failure {
            writeln!(out, "    failure={failure}").expect(WRITE_CANNOT_FAIL);
        }
    }
    if !snapshot.configuration_issues.is_empty() {
        out.push_str("Project MCP configuration errors:\n");
        for issue in &snapshot.configuration_issues {
            writeln!(out, "  {}", issue.message).expect(WRITE_CANNOT_FAIL);
        }
    }
    out
}

/// Renders the one-line health summary.
///
/// A server waiting on authentication is counted as needing authentication and
/// not as whatever its connection is doing, because that is the one state
/// somebody can do something about, and the summary names the first such server
/// so the suggested command is a command they can run as written.
#[must_use]
pub fn render_summary(snapshot: &Snapshot) -> String {
    if snapshot.servers.is_empty() && snapshot.configuration_issues.is_empty() {
        return "MCP: no servers configured. Use /mcp add <name> <command> [args...].".to_owned();
    }
    if snapshot.servers.is_empty() {
        let error_word = if snapshot.configuration_issues.len() == 1 {
            "error"
        } else {
            "errors"
        };
        return format!(
            "MCP: {} project .mcp.json {error_word}. Use /mcp list for details.",
            snapshot.configuration_issues.len()
        );
    }
    let mut ready = 0_usize;
    let mut connecting = 0_usize;
    let mut auth_required = 0_usize;
    let mut failed = 0_usize;
    let mut first_auth_server: Option<&str> = None;
    let mut pending_names = [""; MAX_PENDING_SUMMARY_NAMES];
    let mut pending_count = 0_usize;
    for server in &snapshot.servers {
        if server.source == ConfigSource::Workspace && server.workspace_admission == Some(WorkspaceAdmission::Pending) {
            if pending_count < pending_names.len() {
                pending_names[pending_count] = server.configured_name.as_str();
            }
            pending_count += 1;
        }
        match server.status() {
            ServerStatus::NeedsAuth => {
                auth_required += 1;
                if first_auth_server.is_none() {
                    first_auth_server = Some(&server.configured_name);
                }
            }
            ServerStatus::Ready => ready += 1,
            ServerStatus::Connecting => connecting += 1,
            ServerStatus::Failed => failed += 1,
            ServerStatus::Disabled | ServerStatus::Unavailable | ServerStatus::OnDemand => {}
        }
    }

    let mut out = String::new();
    write!(
        out,
        "MCP: {} {} \u{2014} {ready} ready, {connecting} connecting, {auth_required} needs auth, {failed} failed.",
        snapshot.servers.len(),
        server_word(snapshot.servers.len()),
    )
    .expect(WRITE_CANNOT_FAIL);
    if let Some(name) = first_auth_server {
        write!(
            out,
            " Run /mcp auth {} --open.",
            TerminalSafe::encode(name.as_bytes(), PENDING_NAME_ECHO_LIMIT).into_string()
        )
        .expect(WRITE_CANNOT_FAIL);
    }
    if pending_count > 0 {
        out.push_str(" Pending approval: ");
        let rendered_count = pending_count.min(pending_names.len());
        for (index, name) in pending_names[..rendered_count].iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            out.push_str(&TerminalSafe::encode(name.as_bytes(), PENDING_NAME_ECHO_LIMIT).into_string());
        }
        if pending_count > rendered_count {
            write!(out, ", +{} more", pending_count - rendered_count).expect(WRITE_CANNOT_FAIL);
        }
        out.push('.');
    }
    if !snapshot.configuration_issues.is_empty() {
        write!(
            out,
            " Project .mcp.json errors: {}.",
            snapshot.configuration_issues.len()
        )
        .expect(WRITE_CANNOT_FAIL);
    }
    out.push_str(" Use /mcp list for details.");
    out
}

/// One line naming the servers that need someone once startup discovery has
/// settled, or `None` when nothing does.
#[must_use]
pub fn render_startup_notice(snapshot: &Snapshot) -> Option<String> {
    let mut needs_auth = 0_usize;
    let mut failed = 0_usize;
    let mut first_auth_server: Option<&str> = None;
    for server in &snapshot.servers {
        match server.status() {
            ServerStatus::NeedsAuth => {
                needs_auth += 1;
                first_auth_server.get_or_insert(&server.configured_name);
            }
            ServerStatus::Failed => failed += 1,
            ServerStatus::Disabled
            | ServerStatus::Connecting
            | ServerStatus::Ready
            | ServerStatus::Unavailable
            | ServerStatus::OnDemand => {}
        }
    }
    let attention = needs_auth + failed;
    if attention == 0 {
        return None;
    }
    let mut out = format!(
        "MCP startup: {attention} {} {} attention",
        server_word(attention),
        agreeing_need(attention)
    );
    if needs_auth > 0 {
        write!(out, ", {needs_auth} {} authentication", agreeing_need(needs_auth)).expect(WRITE_CANNOT_FAIL);
    }
    if failed > 0 {
        write!(out, ", {failed} failed").expect(WRITE_CANNOT_FAIL);
    }
    out.push('.');
    if let Some(name) = first_auth_server {
        write!(
            out,
            " Run /mcp auth {} --open.",
            TerminalSafe::encode(name.as_bytes(), PENDING_NAME_ECHO_LIMIT).into_string()
        )
        .expect(WRITE_CANNOT_FAIL);
    }
    out.push_str(" Use /mcp list for details.");
    Some(out)
}

const fn agreeing_need(count: usize) -> &'static str {
    if count == 1 { "needs" } else { "need" }
}

const fn server_word(count: usize) -> &'static str {
    if count == 1 { "server" } else { "servers" }
}

fn unavailable(value: Option<&str>) -> &str {
    value.unwrap_or("unavailable")
}

fn write_optional_count(out: &mut String, count: Option<usize>) {
    match count {
        Some(value) => write!(out, "{value}").expect(WRITE_CANNOT_FAIL),
        None => out.push_str("unknown"),
    }
}

#[cfg(test)]
mod tests;
