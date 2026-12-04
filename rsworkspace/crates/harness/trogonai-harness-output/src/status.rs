//! What the runtime says about itself when asked what it is currently doing.
//!
//! One diagnostic is deliberately not in all three: an MCP configuration error
//! is reported to a shell and to a document, but not into an open session,
//! which was told about it when it failed to load.

mod constants;
use constants::{TERMINAL_SAFE_NO_CEILING, WRITE_CANNOT_FAIL};

use crate::connected_providers::{write_connected_providers_json, write_connected_providers_text};
use crate::mcp_local::McpLocalSnapshot;
use serde::Serialize;
use std::fmt::Write as _;
use trogonai_harness_auth::AuthStatus;
use trogonai_harness_auth::provider_catalog;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_mcp::contract::ProfileConfigWarning;
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_tooling::modes::UnrepresentedPermission;
use trogonai_harness_tooling::{Mode, Modes};
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::{Channel, OutputFormat, ReasoningEffort};

/// Where startup found the model a turn would go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelOrigin {
    /// The `TROGONAI_AGENT_MODEL` environment variable.
    Environment,
    /// A model saved for the selected provider.
    Settings,
    /// The compiled default.
    Default,
}

impl ModelOrigin {
    /// How a status names this origin.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Environment => "TROGONAI_AGENT_MODEL",
            Self::Settings => "settings",
            Self::Default => "default",
        }
    }
}

#[derive(Debug, Clone)]
struct SessionModes<'a> {
    current: &'a Mode,
    registry: &'a Modes,
}

/// What the runtime is set up to do, at the moment it was asked.
#[derive(Debug, Clone)]
pub struct StatusSnapshot<'a> {
    /// The model a turn would go to.
    model: &'a str,
    /// Where startup found `model`, when the caller knows.
    model_origin: Option<ModelOrigin>,
    /// The reasoning effort a new session starts with, when resolved.
    effort: Option<ReasoningEffort>,
    /// Which provider route the resolved model came from.
    provider: ProviderId,
    /// The channel upgrades are taken from.
    update_channel: Channel,
    /// The channel this build came from.
    build_channel: Channel,
    /// The revision this build was cut at, empty when it was not stamped.
    build_revision: &'a str,
    /// How the runtime is signed in.
    auth: AuthStatus,
    /// The way back in, present only when there is no way in yet.
    auth_help: Option<&'a str>,
    /// The error name an MCP configuration file failed to load with.
    mcp_config_error: Option<&'a str>,
    /// A bounded warning about the user-level MCP profile configuration.
    mcp_config_warning: Option<&'a ProfileConfigWarning>,
    /// What is configured locally before any MCP server connects.
    mcp: Option<McpLocalSnapshot<'a>>,
    /// What the runtime confirms before doing.
    permission_mode: PermissionMode,
    modes: Option<SessionModes<'a>>,
    /// The directory a turn is rooted at.
    workspace_root: &'a str,
    /// How many turns the session already holds.
    history_turns: usize,
    /// How many permissions this session has granted.
    session_permission_grants: usize,
    /// How many steps a turn is allowed.
    agent_step_limit: usize,
}

impl<'a> StatusSnapshot<'a> {
    /// The three facts a status has no default for.
    #[must_use]
    pub const fn new(model: &'a str, permission_mode: PermissionMode, workspace_root: &'a str) -> Self {
        Self {
            model,
            model_origin: None,
            effort: None,
            provider: ProviderId::Gateway,
            update_channel: Channel::Stable,
            build_channel: Channel::Stable,
            build_revision: "",
            auth: AuthStatus::new(),
            auth_help: None,
            mcp_config_error: None,
            mcp_config_warning: None,
            mcp: None,
            permission_mode,
            modes: None,
            workspace_root,
            history_turns: 0,
            session_permission_grants: 0,
            agent_step_limit: 0,
        }
    }

    /// Where startup found the model.
    #[must_use]
    pub const fn with_model_origin(mut self, origin: ModelOrigin) -> Self {
        self.model_origin = Some(origin);
        self
    }

    /// The reasoning effort a new session starts with.
    #[must_use]
    pub fn with_effort(mut self, effort: ReasoningEffort) -> Self {
        self.effort = Some(effort);
        self
    }

    /// Which provider route the resolved model came from.
    #[must_use]
    pub const fn with_provider(mut self, provider: ProviderId) -> Self {
        self.provider = provider;
        self
    }

    /// Where upgrades come from and where this build came from.
    #[must_use]
    pub const fn with_channels(mut self, update: Channel, build: Channel) -> Self {
        self.update_channel = update;
        self.build_channel = build;
        self
    }

    /// The revision this build was cut at.
    #[must_use]
    pub const fn with_build_revision(mut self, revision: &'a str) -> Self {
        self.build_revision = revision;
        self
    }

    /// How the runtime is signed in.
    #[must_use]
    pub fn with_auth(mut self, auth: AuthStatus) -> Self {
        self.auth = auth;
        self
    }

    /// The way back in, for a status taken while nothing is signed in.
    #[must_use]
    pub const fn with_auth_help(mut self, help: &'a str) -> Self {
        self.auth_help = Some(help);
        self
    }

    /// The error name an MCP configuration file failed to load with.
    #[must_use]
    pub const fn with_mcp_config_error(mut self, error_name: &'a str) -> Self {
        self.mcp_config_error = Some(error_name);
        self
    }

    /// A bounded warning about the user-level MCP profile configuration.
    #[must_use]
    pub const fn with_mcp_config_warning(mut self, warning: &'a ProfileConfigWarning) -> Self {
        self.mcp_config_warning = Some(warning);
        self
    }

    /// The ACP starting mode and ordered choices, omitted for an empty registry.
    ///
    /// # Errors
    ///
    /// Refuses a nonempty registry that cannot enforce the startup permission.
    pub fn with_modes(mut self, registry: &'a Modes) -> Result<Self, UnrepresentedPermission> {
        self.modes = if registry.iter().next().is_none() {
            None
        } else {
            Some(SessionModes {
                current: registry.initial_mode(self.permission_mode)?,
                registry,
            })
        };
        Ok(self)
    }

    /// How much the session is already carrying.
    #[must_use]
    pub const fn with_counts(
        mut self,
        history_turns: usize,
        session_permission_grants: usize,
        agent_step_limit: usize,
    ) -> Self {
        self.history_turns = history_turns;
        self.session_permission_grants = session_permission_grants;
        self.agent_step_limit = agent_step_limit;
        self
    }

    /// What a caller asking in this format is given.
    #[must_use]
    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }

    /// The lines a shell caller reads, each announcing which command wrote it.
    #[must_use]
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        self.write_lines(&mut out, "[status] ", true, Some("status"));
        out.push('\n');
        out
    }

    /// The same lines for a session that is already open.
    ///
    /// No prefix, because the surface drawing them already said what they are,
    /// and no trailing newline, because it decides what follows them.
    #[must_use]
    pub fn render_interactive_body(&self) -> String {
        let mut out = String::new();
        self.write_lines(&mut out, "", false, None);
        out
    }

    /// The interactive lines as `(name, value)` pairs, for a surface that lays
    /// the names out in a column of its own.
    #[must_use]
    pub fn interactive_facts(&self) -> Vec<(String, String)> {
        self.render_interactive_body()
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    }

    /// The document a `--json` caller was promised.
    #[must_use]
    pub fn render_json(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    /// Every field of the status document, in the order a script reads them.
    pub fn write_json(&self, out: &mut String) {
        out.push_str("{\"kind\":\"status\",\"model\":");
        write_json_string(out, self.model);
        if let Some(origin) = self.model_origin {
            out.push_str(",\"model_origin\":");
            write_json_string(out, origin.label());
        }
        if let Some(effort) = &self.effort {
            out.push_str(",\"effort\":");
            write_json_string(out, effort.label());
        }
        if self.provider != ProviderId::Gateway {
            out.push_str(",\"model_source\":");
            write_json_string(out, provider_catalog::label(&self.provider));
        }
        out.push_str(",\"update_channel\":");
        write_json_string(out, self.update_channel.label());
        out.push_str(",\"build_channel\":");
        write_json_string(out, self.build_channel.label());
        out.push_str(",\"build_revision\":");
        write_json_string(out, self.build_revision);
        if let Some(error_name) = self.mcp_config_error {
            out.push_str(",\"mcp_config_error\":");
            write_json_string(out, error_name);
        }
        if let Some(warning) = self.mcp_config_warning {
            out.push_str(",\"mcp_config_warning\":");
            write_mcp_config_warning_json(out, warning);
        }
        out.push_str(",\"auth\":");
        write_json_string(out, self.auth.active_source_label());
        if self.provider != ProviderId::Gateway {
            out.push_str(",\"connected_providers\":");
            write_connected_providers_json(out, &self.auth);
        }
        write!(out, ",\"auth_refreshable\":{}", self.auth.refreshable()).expect(WRITE_CANNOT_FAIL);
        if self.auth.is_expired() {
            out.push_str(",\"auth_expired\":true");
        }
        if let Some(help) = self.auth_help {
            out.push_str(",\"auth_help\":");
            write_json_string(out, help);
        }
        if let Some(team) = self.auth.team() {
            out.push_str(",\"team\":");
            write_json_string(out, team);
        }
        out.push_str(",\"permission_mode\":");
        write_json_string(out, self.permission_mode.label());
        if let Some(modes) = &self.modes {
            out.push_str(",\"mode\":");
            write_json_string(out, modes.current.id().as_str());
            out.push_str(",\"modes\":[");
            for (index, mode) in modes.registry.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str("{\"id\":");
                write_json_string(out, mode.id().as_str());
                out.push_str(",\"name\":");
                write_json_string(out, mode.name());
                out.push_str(",\"description\":");
                write_json_string(out, mode.description());
                out.push('}');
            }
            out.push(']');
        }
        out.push_str(",\"workspace\":");
        write_json_string(out, self.workspace_root);
        write!(out, ",\"history_turns\":{}", self.history_turns).expect(WRITE_CANNOT_FAIL);
        write!(out, ",\"session_permission_grants\":{}", self.session_permission_grants).expect(WRITE_CANNOT_FAIL);
        write!(out, ",\"agent_step_limit\":{}", self.agent_step_limit).expect(WRITE_CANNOT_FAIL);
        if let Some(mcp) = &self.mcp {
            out.push_str(",\"mcp\":");
            mcp.write_json(out);
        }
        out.push('}');
    }

    /// Every line but the last one's terminator.
    fn write_lines(&self, out: &mut String, prefix: &str, with_mcp_diagnostics: bool, mcp_prefix: Option<&str>) {
        writeln!(out, "{prefix}model={}", self.model).expect(WRITE_CANNOT_FAIL);
        if let Some(origin) = self.model_origin {
            writeln!(out, "{prefix}model_origin={}", origin.label()).expect(WRITE_CANNOT_FAIL);
        }
        if let Some(effort) = &self.effort {
            writeln!(out, "{prefix}effort={}", effort.label()).expect(WRITE_CANNOT_FAIL);
        }
        if self.provider != ProviderId::Gateway {
            writeln!(out, "{prefix}model_source={}", provider_catalog::label(&self.provider)).expect(WRITE_CANNOT_FAIL);
        }
        writeln!(out, "{prefix}update_channel={}", self.update_channel.label()).expect(WRITE_CANNOT_FAIL);
        writeln!(out, "{prefix}build_channel={}", self.build_channel.label()).expect(WRITE_CANNOT_FAIL);
        if !self.build_revision.is_empty() {
            writeln!(out, "{prefix}build_revision={}", self.build_revision).expect(WRITE_CANNOT_FAIL);
        }
        if with_mcp_diagnostics {
            if let Some(error_name) = self.mcp_config_error {
                writeln!(out, "{prefix}mcp_config_error={error_name}").expect(WRITE_CANNOT_FAIL);
            }
            if let Some(warning) = self.mcp_config_warning {
                write!(out, "{prefix}mcp_config_warning={}", warning.cause.label()).expect(WRITE_CANNOT_FAIL);
                if let Some(key) = warning.key() {
                    write!(out, " key=").expect(WRITE_CANNOT_FAIL);
                    write_terminal_safe(out, key);
                }
                writeln!(out, " additional_matches={}", warning.additional_matches).expect(WRITE_CANNOT_FAIL);
            }
        }
        writeln!(out, "{prefix}auth={}", self.auth.active_source_label()).expect(WRITE_CANNOT_FAIL);
        if self.provider != ProviderId::Gateway {
            write!(out, "{prefix}connected_providers=").expect(WRITE_CANNOT_FAIL);
            write_connected_providers_text(out, &self.auth);
            out.push('\n');
        }
        writeln!(out, "{prefix}auth_refreshable={}", self.auth.refreshable()).expect(WRITE_CANNOT_FAIL);
        if self.auth.is_expired() {
            writeln!(out, "{prefix}auth_expired=true").expect(WRITE_CANNOT_FAIL);
        }
        if let Some(help) = self.auth_help {
            writeln!(out, "{prefix}auth_help={help}").expect(WRITE_CANNOT_FAIL);
        }
        if let Some(team) = self.auth.team() {
            writeln!(out, "{prefix}team={team}").expect(WRITE_CANNOT_FAIL);
        }
        writeln!(out, "{prefix}permission_mode={}", self.permission_mode.display_label()).expect(WRITE_CANNOT_FAIL);
        if let Some(modes) = &self.modes {
            write!(out, "{prefix}mode=").expect(WRITE_CANNOT_FAIL);
            write_terminal_safe(out, modes.current.id().as_str());
            out.push('\n');
            for mode in modes.registry.iter() {
                write!(out, "{prefix}mode_option=").expect(WRITE_CANNOT_FAIL);
                write_terminal_safe(out, mode.id().as_str());
                out.push_str(" name=");
                write_terminal_safe(out, mode.name());
                out.push_str(" description=");
                write_terminal_safe(out, mode.description());
                out.push('\n');
            }
        }
        writeln!(out, "{prefix}workspace={}", self.workspace_root).expect(WRITE_CANNOT_FAIL);
        writeln!(out, "{prefix}history_turns={}", self.history_turns).expect(WRITE_CANNOT_FAIL);
        writeln!(
            out,
            "{prefix}session_permission_grants={}",
            self.session_permission_grants
        )
        .expect(WRITE_CANNOT_FAIL);
        write!(out, "{prefix}agent_step_limit={}", self.agent_step_limit).expect(WRITE_CANNOT_FAIL);
        if let Some(mcp_prefix) = mcp_prefix
            && let Some(mcp) = &self.mcp
        {
            out.push('\n');
            mcp.write_text(out, mcp_prefix);
        }
    }
}

fn write_terminal_safe(out: &mut String, raw: &str) {
    out.push_str(&TerminalSafe::encode(raw.as_bytes(), TERMINAL_SAFE_NO_CEILING).into_string());
}

fn write_json_string(out: &mut String, value: &str) {
    out.push_str(&serde_json::to_string(value).expect("a status field is always serializable"));
}

fn write_mcp_config_warning_json(out: &mut String, warning: &ProfileConfigWarning) {
    #[derive(Serialize)]
    struct WarningDocument<'a> {
        cause: &'static str,
        key: Option<&'a str>,
        additional_matches: usize,
    }

    let document = WarningDocument {
        cause: warning.cause.label(),
        key: warning.key(),
        additional_matches: warning.additional_matches,
    };
    out.push_str(&serde_json::to_string(&document).expect("an MCP config warning is always serializable"));
}

#[cfg(test)]
mod tests;
