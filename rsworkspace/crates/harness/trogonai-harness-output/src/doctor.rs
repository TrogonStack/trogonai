//! What the runtime found when it was asked to check itself over.
//!
//! The tally comes first in both renderings. A person running `trogonai-agent doctor`
//! because something is wrong wants to know how many things are wrong before
//! reading about any of them, and a script wants to branch on `fail_count`
//! without walking the list.

mod constants;
pub use constants::DEFAULT_SESSION_DIAGNOSTICS_LIMIT;
use constants::WRITE_CANNOT_FAIL;

use crate::mcp_local::McpLocalSnapshot;
use serde::Serialize;
use std::fmt::Write as _;
use trogonai_harness_auth::AuthStatus;
use trogonai_harness_auth::provider_catalog;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_types::OutputFormat;
use trogonai_harness_types::provider::ProviderId;

/// How a single check came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    /// Nothing to do about this one.
    Ok,
    /// Usable, but not the way it was meant to be set up.
    Warn,
    /// Something a run will actually trip over.
    Fail,
}

impl CheckStatus {
    /// The name this outcome is written as, in both renderings.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }
}

/// One thing the runtime looked at, and what it found.
///
/// Here the detail is owned outright: a check whose detail is a fixed sentence pays one copy at
/// the moment it is built, which is a great deal cheaper than a field that exists to be
/// forgotten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// What was looked at.
    name: String,
    /// How it came out.
    status: CheckStatus,
    /// What a person is told about it.
    detail: String,
}

impl Check {
    /// What was looked at, how it came out, and what to say about it.
    #[must_use]
    pub fn new(name: impl Into<String>, status: CheckStatus, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status,
            detail: detail.into(),
        }
    }

    /// What was looked at.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// How it came out.
    #[must_use]
    pub const fn status(&self) -> CheckStatus {
        self.status
    }

    /// What a person is told about it.
    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

/// How many checks came out each way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CheckCounts {
    /// How many had nothing to report.
    ok: usize,
    /// How many were usable but not as intended.
    warn: usize,
    /// How many a run would trip over.
    fail: usize,
}

impl CheckCounts {
    /// The tally of a set of checks.
    fn of(checks: &[Check]) -> Self {
        let mut counts = Self::default();
        for entry in checks {
            match entry.status {
                CheckStatus::Ok => counts.ok += 1,
                CheckStatus::Warn => counts.warn += 1,
                CheckStatus::Fail => counts.fail += 1,
            }
        }
        counts
    }
}

/// What the runtime found when it checked itself over, at the moment it was asked.
#[derive(Debug, Clone)]
pub struct DoctorSnapshot<'a> {
    /// The directory a turn would be rooted at.
    workspace_root: &'a str,
    /// The model a turn would go to.
    model: &'a str,
    /// Which provider route the resolved model came from.
    provider: ProviderId,
    /// How the runtime is signed in.
    auth: AuthStatus,
    /// What the runtime confirms before doing.
    permission_mode: PermissionMode,
    /// How many steps a turn is allowed.
    agent_step_limit: usize,
    /// Everything that was looked at.
    checks: &'a [Check],
    /// What is configured locally before any MCP server connects.
    mcp: Option<McpLocalSnapshot<'a>>,
}

impl<'a> DoctorSnapshot<'a> {
    /// The four facts a report has no default for.
    #[must_use]
    pub const fn new(
        workspace_root: &'a str,
        model: &'a str,
        permission_mode: PermissionMode,
        agent_step_limit: usize,
    ) -> Self {
        Self {
            workspace_root,
            model,
            provider: ProviderId::Gateway,
            auth: AuthStatus::new(),
            permission_mode,
            agent_step_limit,
            checks: &[],
            mcp: None,
        }
    }

    /// Which provider route the resolved model came from.
    #[must_use]
    pub const fn with_provider(mut self, provider: ProviderId) -> Self {
        self.provider = provider;
        self
    }

    /// How the runtime is signed in.
    #[must_use]
    pub fn with_auth(mut self, auth: AuthStatus) -> Self {
        self.auth = auth;
        self
    }

    /// Everything that was looked at.
    #[must_use]
    pub const fn with_checks(mut self, checks: &'a [Check]) -> Self {
        self.checks = checks;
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

    /// The lines a person reads.
    #[must_use]
    pub fn render_text(&self) -> String {
        let counts = CheckCounts::of(self.checks);
        let mut out = String::new();

        writeln!(
            out,
            "[doctor] ok={} warn={} fail={}",
            counts.ok, counts.warn, counts.fail
        )
        .expect(WRITE_CANNOT_FAIL);
        writeln!(out, "[doctor] workspace={}", self.workspace_root).expect(WRITE_CANNOT_FAIL);
        writeln!(out, "[doctor] model={}", self.model).expect(WRITE_CANNOT_FAIL);
        if self.provider != ProviderId::Gateway {
            writeln!(out, "[doctor] model_source={}", provider_catalog::label(&self.provider))
                .expect(WRITE_CANNOT_FAIL);
        }
        writeln!(out, "[doctor] auth={}", self.auth.active_source_label()).expect(WRITE_CANNOT_FAIL);
        writeln!(out, "[doctor] auth_refreshable={}", self.auth.refreshable()).expect(WRITE_CANNOT_FAIL);
        if self.auth.is_expired() {
            out.push_str("[doctor] auth_expired=true\n");
        }
        if let Some(team) = self.auth.team() {
            writeln!(out, "[doctor] team={team}").expect(WRITE_CANNOT_FAIL);
        }
        writeln!(out, "[doctor] permission_mode={}", self.permission_mode.display_label()).expect(WRITE_CANNOT_FAIL);
        writeln!(out, "[doctor] agent_step_limit={}", self.agent_step_limit).expect(WRITE_CANNOT_FAIL);
        if let Some(mcp) = &self.mcp {
            mcp.write_text(&mut out, "doctor");
        }

        for entry in self.checks {
            writeln!(out, "[{}] {}: {}", entry.status.label(), entry.name, entry.detail).expect(WRITE_CANNOT_FAIL);
        }

        out
    }

    /// The document a `--json` caller was promised.
    #[must_use]
    pub fn render_json(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    /// Every field of the doctor document, in the order a script reads them.
    pub fn write_json(&self, out: &mut String) {
        let counts = CheckCounts::of(self.checks);
        let document = DoctorDocument {
            kind: "doctor",
            ok_count: counts.ok,
            warn_count: counts.warn,
            fail_count: counts.fail,
            workspace: self.workspace_root,
            model: self.model,
            model_source: (self.provider != ProviderId::Gateway).then(|| provider_catalog::label(&self.provider)),
            auth: self.auth.active_source_label(),
            auth_refreshable: self.auth.refreshable(),
            auth_expired: self.auth.is_expired().then_some(true),
            team: self.auth.team(),
            permission_mode: self.permission_mode.label(),
            agent_step_limit: self.agent_step_limit,
            checks: self
                .checks
                .iter()
                .map(|entry| CheckDocument {
                    name: &entry.name,
                    status: entry.status.label(),
                    detail: &entry.detail,
                })
                .collect(),
        };
        let mut json = serde_json::to_string(&document).expect("a doctor document is always serializable");
        if let Some(mcp) = &self.mcp {
            json.pop();
            json.push_str(",\"mcp\":");
            mcp.write_json(&mut json);
            json.push('}');
        }
        out.push_str(&json);
    }
}

/// The doctor document, whose field order is the key order it renders in.
#[derive(Debug, Serialize)]
struct DoctorDocument<'a> {
    /// Which command wrote this.
    kind: &'static str,
    /// How many checks had nothing to report.
    ok_count: usize,
    /// How many were usable but not as intended.
    warn_count: usize,
    /// How many a run would trip over.
    fail_count: usize,
    /// The directory a turn would be rooted at.
    workspace: &'a str,
    /// The model a turn would go to.
    model: &'a str,
    /// Which provider route the resolved model came from.
    #[serde(skip_serializing_if = "Option::is_none")]
    model_source: Option<&'a str>,
    /// Which source answered.
    auth: &'static str,
    /// Whether that source can renew itself.
    auth_refreshable: bool,
    /// Present only when the credential has aged out.
    #[serde(skip_serializing_if = "Option::is_none")]
    auth_expired: Option<bool>,
    /// The team the credential named.
    #[serde(skip_serializing_if = "Option::is_none")]
    team: Option<&'a str>,
    /// What the runtime confirms before doing.
    permission_mode: &'static str,
    /// How many steps a turn is allowed.
    agent_step_limit: usize,
    /// Everything that was looked at.
    checks: Vec<CheckDocument<'a>>,
}

/// One check, as a `--json` caller reads it.
#[derive(Debug, Serialize)]
struct CheckDocument<'a> {
    /// What was looked at.
    name: &'a str,
    /// How it came out.
    status: &'static str,
    /// What a person is told about it.
    detail: &'a str,
}

#[cfg(test)]
mod tests;
