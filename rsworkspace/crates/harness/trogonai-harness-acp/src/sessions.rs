//! Session identity, listing and the options, modes and slash commands a
//! session offers, shared by `session/new`, `session/load`, `session/resume`,
//! `session/set_config_option` and `session/list`.

use std::path::Path;

use thiserror::Error;
use trogonai_harness_gateway::CatalogEntry;
use trogonai_harness_gateway::capabilities::{Capabilities, Reasoning};
use trogonai_harness_session::ResumableSessionContinuation;
use trogonai_harness_tooling::Modes;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::service_tier::{PremiumLatencyCapability, ServiceTierPreference};
use trogonai_harness_types::{ProviderId, SessionId, UnixMillis};

use crate::wire::{ConfigCategory, ConfigChoice, ConfigOption, ModeSummary};

/// Which entry point asked to restore a session, and what that implies for
/// how much of it comes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreKind {
    /// `session/load`: the client wants the session's history replayed.
    Load,
    /// `session/resume`: the client already has the history; it only wants
    /// the session made active again.
    Reconnect,
}

impl RestoreKind {
    /// Whether restoring under this kind replays the session's history back
    /// to the client.
    #[must_use]
    pub const fn replays_history(self) -> bool {
        matches!(self, Self::Load)
    }
}

/// Whether `active_session_id` names the same session as `requested_session_id`.
#[must_use]
pub fn same_session_id(active_session_id: &str, requested_session_id: &str) -> bool {
    active_session_id == requested_session_id
}

const fn is_leap_year(year: u32) -> bool {
    if !year.is_multiple_of(4) {
        return false;
    }
    if !year.is_multiple_of(100) {
        return true;
    }
    year.is_multiple_of(400)
}

const fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        _ => 28,
    }
}

/// Formats a millisecond Unix timestamp as `YYYY-MM-DDTHH:MM:SSZ`.
#[must_use]
pub fn format_iso8601(timestamp_ms: i64) -> String {
    let epoch_secs = (timestamp_ms / 1000) as u64;
    let day_seconds = epoch_secs % 86400;
    let mut day_of_epoch = epoch_secs / 86400;

    let mut year: u32 = 1970;
    loop {
        let year_size: u64 = if is_leap_year(year) { 366 } else { 365 };
        if day_of_epoch < year_size {
            break;
        }
        day_of_epoch -= year_size;
        year += 1;
    }

    let mut month: u32 = 1;
    let mut day_index = day_of_epoch;
    loop {
        let month_size = u64::from(days_in_month(year, month));
        if day_index < month_size {
            break;
        }
        day_index -= month_size;
        month += 1;
    }

    format!(
        "{year:04}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}Z",
        day = day_index + 1,
        hours = day_seconds / 3600,
        minutes = (day_seconds % 3600) / 60,
        seconds = day_seconds % 60,
    )
}

/// Builds the `model` entry of a `session/set_config_option` catalog reply.
///
/// When `current` names no entry in `catalog` - a model chosen before the catalog last
/// refreshed, say - it is still listed as an option under its own id, so the client always has
/// something selected that matches what the session is actually running.
#[must_use]
pub fn model_config_option(current: &str, catalog: Option<&[CatalogEntry]>) -> ConfigOption {
    let mut choices: Vec<ConfigChoice> = Vec::new();
    let mut wrote_current = false;
    for entry in catalog.unwrap_or(&[]) {
        let id = entry.id.as_str();
        choices.push(ConfigChoice::new(
            id,
            entry.name.as_ref().map_or(id, |name| name.as_str()),
        ));
        if id == current {
            wrote_current = true;
        }
    }
    if !wrote_current {
        choices.push(ConfigChoice::new(current, current));
    }
    ConfigOption {
        id: "model",
        name: "Model",
        description: None,
        category: ConfigCategory::Model,
        current: current.to_owned(),
        choices,
    }
}

/// Builds the `mode` entry of a `session/set_config_option` catalog reply.
#[must_use]
pub fn mode_config_option(modes: &Modes, current: &str) -> ConfigOption {
    let choices = modes
        .iter()
        .map(|mode| ConfigChoice {
            value: mode.id().as_str().to_owned(),
            name: mode.name().to_owned(),
            description: Some(mode.description().to_owned()),
            permission_mode: Some(mode.permission_mode().label().to_owned()),
        })
        .collect();
    ConfigOption {
        id: "mode",
        name: "Session Mode",
        description: Some("Controls how the agent requests permission"),
        category: ConfigCategory::Mode,
        current: current.to_owned(),
        choices,
    }
}

/// The modes a session can be in, for a session's setup response.
#[must_use]
pub fn mode_summaries(modes: &Modes) -> Vec<ModeSummary> {
    modes
        .iter()
        .map(|mode| ModeSummary {
            id: mode.id().as_str().to_owned(),
            name: mode.name().to_owned(),
            description: mode.description().to_owned(),
        })
        .collect()
}

mod constants;
pub use constants::SLASH_COMMANDS;

/// Builds the `provider` entry of a `session/set_config_option` catalog reply.
#[must_use]
pub fn provider_config_option(current: ProviderId, configured: &trogonai_harness_config::Registry) -> ConfigOption {
    let current_value = current.label();
    let mut choices = vec![
        ConfigChoice::new("gateway", "Vercel AI Gateway"),
        ConfigChoice::new("codex", "Codex subscription"),
    ];
    if !cfg!(target_arch = "wasm32") {
        choices.push(ConfigChoice::new("grok", "Grok subscription"));
    }
    // A provider declared in settings, or built in, can be switched to
    // wherever a provider switch is possible at all.
    if !cfg!(target_arch = "wasm32") {
        for definition in configured.all() {
            choices.push(ConfigChoice::new(definition.id.clone(), definition.id.clone()));
        }
    }
    // A select whose current value is not one of its options is one a client
    // cannot draw. A configured provider the registry no longer answers for
    // is still the route the session is on.
    if !choices.iter().any(|choice| choice.value == current_value) {
        choices.push(ConfigChoice::new(
            current_value,
            trogonai_harness_auth::provider_catalog::label(&current),
        ));
    }
    ConfigOption {
        id: "provider",
        name: "Provider",
        description: None,
        category: ConfigCategory::Model,
        current: current_value.to_owned(),
        choices,
    }
}

/// Reasoning-effort selector state for the active session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffortConfigState {
    /// Levels the active model advertises.
    pub efforts: Vec<ReasoningEffort>,
    /// What the session is running now.
    pub current: ReasoningEffort,
}

/// Builds the `effort` entry of a `session/set_config_option` catalog reply.
#[must_use]
pub fn effort_config_option(efforts: &[ReasoningEffort], current: &ReasoningEffort) -> ConfigOption {
    let mut choices = vec![ConfigChoice::new("auto", "default")];
    let mut current_listed = current.is_default();
    for effort in efforts {
        if effort == current {
            current_listed = true;
        }
        choices.push(ConfigChoice::new(effort.label(), effort.display_label()));
    }
    if !current_listed {
        choices.push(ConfigChoice::new(current.label(), current.display_label()));
    }
    ConfigOption {
        id: "effort",
        name: "Reasoning Effort",
        description: Some("Controls how much the model thinks before responding"),
        category: ConfigCategory::ThoughtLevel,
        current: current.label().to_owned(),
        choices,
    }
}

/// Whether `effort` is automatic or one of the advertised levels.
#[must_use]
pub fn effort_supported_by(efforts: &[ReasoningEffort], effort: &ReasoningEffort) -> bool {
    if effort.is_default() {
        return true;
    }
    efforts.iter().any(|option| option == effort)
}

/// Reasoning-effort selector state for `model`, or none when the model offers
/// no selectable levels.
#[must_use]
pub fn effort_config_state(capabilities: &Capabilities, current: &ReasoningEffort) -> Option<EffortConfigState> {
    let Reasoning::Selectable(levels) = capabilities.reasoning() else {
        return None;
    };
    let efforts: Vec<ReasoningEffort> = levels.levels().to_vec();
    if efforts.is_empty() {
        return None;
    }
    Some(EffortConfigState {
        efforts,
        current: current.clone(),
    })
}

/// An explicit ACP speed choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionSpeedControl {
    /// Select the ordinary Fast lane.
    Fast(crate::embedding::FastModeChoice),
    /// Select the paid latency lane.
    Ultrafast(trogonai_harness_types::service_tier::ServiceTierPreference),
}

impl SessionSpeedControl {
    /// Parses the exact ACP boolean vocabulary.
    #[must_use]
    pub fn parse(id: &str, value: &str) -> Option<Self> {
        match id {
            "fast" => crate::embedding::FastModeChoice::parse_config_value(value).map(Self::Fast),
            "ultrafast" => match value {
                "true" => Some(Self::Ultrafast(
                    trogonai_harness_types::service_tier::ServiceTierPreference::Ultrafast,
                )),
                "false" => Some(Self::Ultrafast(
                    trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                )),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether this choice enables its speed lane.
    #[must_use]
    pub fn enabled(self) -> bool {
        match self {
            Self::Fast(choice) => choice == crate::embedding::FastModeChoice::On,
            Self::Ultrafast(choice) => choice.enabled(),
        }
    }

    /// Applies this choice to the current preferences.
    #[must_use]
    pub fn select(self, current: SessionSpeedSelection) -> SessionSpeedSelection {
        match self {
            Self::Fast(choice) => current.with_fast(choice),
            Self::Ultrafast(choice) => current.with_service_tier(choice),
        }
    }
}

/// A session's speed choices, including the host's temporary premium override.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionSpeedSelection {
    fast: crate::embedding::FastModeChoice,
    tier: trogonai_harness_types::service_tier::ServiceTierSelection,
}

impl SessionSpeedSelection {
    /// Captures the session's current choices.
    #[must_use]
    pub fn current(settings: &crate::active_session::SessionSettings) -> Self {
        Self {
            fast: if settings.fast_mode {
                crate::embedding::FastModeChoice::On
            } else {
                crate::embedding::FastModeChoice::Off
            },
            tier: settings.service_tier,
        }
    }

    /// Removes choices the selected route cannot serve.
    #[must_use]
    pub fn supported(mut self, capabilities: &Capabilities, provider: ProviderId) -> Self {
        if !capabilities.features().fast_mode {
            self.fast = crate::embedding::FastModeChoice::Off;
        }
        if provider != ProviderId::Gateway
            || capabilities.features().premium_latency != PremiumLatencyCapability::Ultrafast
        {
            self.tier.persisted = ServiceTierPreference::Off;
            if self.tier.process_override.is_some_and(|tier| tier.enabled()) {
                self.tier.process_override = Some(ServiceTierPreference::Off);
            }
        }
        if self.tier.effective().enabled() {
            self.fast = crate::embedding::FastModeChoice::Off;
        }
        self
    }

    /// Removes premium choices the host cannot admit.
    #[must_use]
    pub fn admitted(mut self, capability: trogonai_harness_types::service_tier::PremiumLatencyCapability) -> Self {
        if capability != PremiumLatencyCapability::Ultrafast {
            self.tier.persisted = ServiceTierPreference::Off;
            if self.tier.process_override.is_some_and(ServiceTierPreference::enabled) {
                self.tier.process_override = Some(ServiceTierPreference::Off);
            }
        }
        self
    }

    /// Selects a durable paid latency preference and clears Fast when enabled.
    #[must_use]
    pub fn with_service_tier(mut self, tier: trogonai_harness_types::service_tier::ServiceTierPreference) -> Self {
        self.tier = trogonai_harness_types::service_tier::ServiceTierSelection {
            persisted: tier,
            process_override: None,
        };
        if tier.enabled() {
            self.fast = crate::embedding::FastModeChoice::Off;
        }
        self
    }

    /// Selects Fast while preserving premium preferences for an explicit off.
    #[must_use]
    pub fn with_fast(mut self, fast: crate::embedding::FastModeChoice) -> Self {
        self.fast = fast;
        if fast == crate::embedding::FastModeChoice::On {
            self.tier = trogonai_harness_types::service_tier::ServiceTierSelection::default();
        }
        self
    }

    /// Whether Fast is explicitly selected.
    #[must_use]
    pub fn fast_mode(self) -> bool {
        self.fast == crate::embedding::FastModeChoice::On
    }

    /// The durable premium preference.
    #[must_use]
    pub fn service_tier(self) -> trogonai_harness_types::service_tier::ServiceTierSelection {
        self.tier
    }

    /// Publishes choices after the durable write succeeds.
    pub fn apply(self, settings: &mut crate::active_session::SessionSettings) {
        settings.fast_mode = self.fast_mode();
        settings.service_tier = self.tier;
    }
}

/// The capability-supported Fast selector.
#[must_use]
pub fn fast_config_option(capabilities: &Capabilities, current: bool) -> Option<ConfigOption> {
    capabilities
        .features()
        .fast_mode
        .then(|| on_off_option("fast", "Fast", "On", current))
}

/// A paid latency selector offered only after host admission.
#[must_use]
pub fn premium_config_option(
    capability: trogonai_harness_types::service_tier::PremiumLatencyCapability,
    current: trogonai_harness_types::service_tier::ServiceTierPreference,
) -> Option<ConfigOption> {
    (capability == trogonai_harness_types::service_tier::PremiumLatencyCapability::Ultrafast).then(|| {
        on_off_option(
            "ultrafast",
            "Ultrafast (additional cost)",
            "On (additional cost)",
            current.enabled(),
        )
    })
}

/// A switch, which the protocol has a client draw as a two-value select.
fn on_off_option(id: &'static str, name: &'static str, on: &str, current: bool) -> ConfigOption {
    ConfigOption {
        id,
        name,
        description: None,
        category: ConfigCategory::Other,
        current: if current { "true" } else { "false" }.to_owned(),
        choices: vec![ConfigChoice::new("false", "Off"), ConfigChoice::new("true", on)],
    }
}

/// What `session/list` accepted as parameters.
///
/// An omitted field is absent rather than empty: a client that names no `cwd` lists under the
/// connection's workspace, and a client that names no `cursor` starts at the beginning.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListSessionsParams {
    /// Absolute workspace path to list under, when the client named one.
    pub cwd: Option<String>,
    /// Where a previous page left off, when the client sent a cursor.
    pub continuation: Option<ResumableSessionContinuation>,
}

/// Why `session/list` params could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ListSessionsParamsError {
    /// The params were present but not a JSON object, or a field was the wrong shape.
    #[error("Invalid params")]
    InvalidParams,
}

/// Reads the optional `cwd` and `cursor` from a `session/list` request.
///
/// # Errors
///
/// [`ListSessionsParamsError::InvalidParams`] when a present field is malformed.
pub fn parse_list_sessions_params(
    params: Option<&serde_json::Value>,
) -> Result<ListSessionsParams, ListSessionsParamsError> {
    let Some(params) = params else {
        return Ok(ListSessionsParams::default());
    };
    let object = params.as_object().ok_or(ListSessionsParamsError::InvalidParams)?;

    let mut result = ListSessionsParams::default();
    if let Some(cwd) = object.get("cwd")
        && !cwd.is_null()
    {
        let cwd = cwd
            .as_str()
            .filter(|cwd| Path::new(cwd).is_absolute())
            .ok_or(ListSessionsParamsError::InvalidParams)?;
        result.cwd = Some(cwd.to_owned());
    }
    if let Some(cursor) = object.get("cursor")
        && !cursor.is_null()
    {
        let cursor = cursor.as_str().ok_or(ListSessionsParamsError::InvalidParams)?;
        result.continuation = Some(parse_list_cursor(cursor)?);
    }
    Ok(result)
}

/// Decodes a `session/list` cursor into the store's page continuation.
///
/// The wire form is `v1:<updated_at_ms>:<id>`.
///
/// # Errors
///
/// [`ListSessionsParamsError::InvalidParams`] when the cursor is empty, too
/// long, the wrong version, or names an unusable session id.
pub fn parse_list_cursor(raw: &str) -> Result<ResumableSessionContinuation, ListSessionsParamsError> {
    if raw.is_empty() || raw.len() > 320 {
        return Err(ListSessionsParamsError::InvalidParams);
    }
    let mut fields = raw.split(':');
    if fields.next() != Some("v1") {
        return Err(ListSessionsParamsError::InvalidParams);
    }
    let updated_at_ms = fields
        .next()
        .ok_or(ListSessionsParamsError::InvalidParams)?
        .parse::<i64>()
        .map_err(|_| ListSessionsParamsError::InvalidParams)?;
    let id = fields.next().ok_or(ListSessionsParamsError::InvalidParams)?;
    if updated_at_ms < 0 || fields.next().is_some() {
        return Err(ListSessionsParamsError::InvalidParams);
    }
    let id = SessionId::new(id).map_err(|_| ListSessionsParamsError::InvalidParams)?;
    Ok(ResumableSessionContinuation {
        updated_at_ms: UnixMillis::new(updated_at_ms),
        id,
    })
}

#[cfg(test)]
mod tests;
