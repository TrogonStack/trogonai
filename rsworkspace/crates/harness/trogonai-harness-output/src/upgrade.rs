//! What an upgrade did, said the same way to a person and to a script.

mod constants;
pub use constants::SHORT_REVISION_CHARS;

use serde::Serialize;
use std::fmt::Write as _;
use trogonai_harness_types::{Channel, OutputFormat};

/// What became of the upgrade.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeStatus {
    /// A newer build was installed.
    Upgraded,
    /// There was nothing newer to install.
    UpToDate,
    /// The upgrade did not happen.
    Failed,
}

impl UpgradeStatus {
    /// The name this outcome is written as.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Upgraded => "upgraded",
            Self::UpToDate => "up_to_date",
            Self::Failed => "failed",
        }
    }
}

/// What an upgrade found and what it did about it.
#[derive(Debug, Clone, Copy)]
pub struct UpgradeReport<'a> {
    /// The version that was running.
    current: &'a str,
    /// The newest version on the channel.
    latest: &'a str,
    /// The channel the upgrade was taken from.
    channel: Channel,
    /// The channel the running build came from.
    current_channel: Channel,
    /// The revision the running build was cut at.
    current_revision: &'a str,
    /// The revision the newest build was cut at.
    latest_revision: &'a str,
    /// What became of the upgrade.
    status: UpgradeStatus,
}

impl<'a> UpgradeReport<'a> {
    /// What was running, what is available, and what happened.
    #[must_use]
    pub const fn new(current: &'a str, latest: &'a str, status: UpgradeStatus) -> Self {
        Self {
            current,
            latest,
            channel: Channel::Stable,
            current_channel: Channel::Stable,
            current_revision: "",
            latest_revision: "",
            status,
        }
    }

    /// Which channel was asked for, and which one the running build came from.
    #[must_use]
    pub const fn with_channels(mut self, channel: Channel, current_channel: Channel) -> Self {
        self.channel = channel;
        self.current_channel = current_channel;
        self
    }

    /// The revisions the two builds were cut at.
    #[must_use]
    pub const fn with_revisions(mut self, current: &'a str, latest: &'a str) -> Self {
        self.current_revision = current;
        self.latest_revision = latest;
        self
    }

    /// Whether this report is about a dev build the runtime can name a revision for.
    ///
    /// Both halves matter: the channel decides whether a revision is worth
    /// printing, and a dev build whose revision nobody recorded has nothing to
    /// print in place of one.
    const fn names_a_revision(&self) -> bool {
        matches!(self.channel, Channel::Dev) && !self.latest_revision.is_empty()
    }

    /// Whether anything here is not the plain stable-to-stable story.
    fn is_worth_spelling_out(&self) -> bool {
        !matches!(self.channel, Channel::Stable)
            || !matches!(self.current_channel, Channel::Stable)
            || !self.latest_revision.is_empty()
    }
}

/// What a caller is told about an upgrade.
///
/// The failure carries the message rather than sitting beside it as one more optional field.
#[derive(Debug, Clone, Copy)]
pub enum UpgradeSnapshot<'a> {
    /// The upgrade ran and this is what it found.
    Reported(UpgradeReport<'a>),
    /// The upgrade could not be attempted, and this is why.
    Failed {
        /// What went wrong.
        message: &'a str,
    },
}

impl<'a> UpgradeSnapshot<'a> {
    /// What a caller asking in this format is given.
    #[must_use]
    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }

    /// The sentence a person reads.
    #[must_use]
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        let report = match self {
            Self::Failed { message } => {
                let _ = writeln!(out, "error: {message}");
                return out;
            }
            Self::Reported(report) => report,
        };

        match report.status {
            UpgradeStatus::Upgraded => {
                out.push_str("upgraded to ");
                if report.names_a_revision() {
                    let _ = write!(out, "dev {} (", short_revision(report.latest_revision));
                    write_version(&mut out, report.latest);
                    out.push(')');
                } else {
                    write_version(&mut out, report.latest);
                }
                out.push('\n');
            }
            UpgradeStatus::UpToDate => {
                if report.names_a_revision() {
                    let _ = write!(
                        out,
                        "trogonai-agent dev {} is already up to date (",
                        short_revision(report.latest_revision)
                    );
                } else {
                    out.push_str("trogonai-agent is already up to date (");
                }
                write_version(&mut out, report.latest);
                out.push_str(")\n");
            }
            UpgradeStatus::Failed => out.push_str("upgrade failed\n"),
        }
        out
    }

    /// The document a `--json` caller was promised.
    #[must_use]
    #[expect(
        clippy::expect_used,
        reason = "serializing strings, numbers and flags into a string cannot fail"
    )]
    pub fn render_json(&self) -> String {
        let document = match self {
            Self::Failed { message } => UpgradeDocument {
                kind: "upgrade",
                error: Some(message),
                ..UpgradeDocument::empty()
            },
            Self::Reported(report) => {
                let spell_out = report.is_worth_spelling_out();
                UpgradeDocument {
                    kind: "upgrade",
                    error: None,
                    current: Some(report.current),
                    latest: Some(report.latest),
                    channel: spell_out.then(|| report.channel.label()),
                    current_channel: spell_out.then(|| report.current_channel.label()),
                    current_revision: spell_out.then_some(report.current_revision),
                    latest_revision: spell_out.then_some(report.latest_revision),
                    status: Some(report.status.label()),
                }
            }
        };
        serde_json::to_string(&document).expect("an upgrade document is always serializable")
    }
}

/// A version, always spelled with the `v` a person expects.
///
/// A release feed writes the tag either way, and two upgrades in a row
/// reporting `v0.2.0` and `0.2.1` read as two different kinds of thing.
fn write_version(out: &mut String, version: &str) {
    if !version.starts_with('v') {
        out.push('v');
    }
    out.push_str(version);
}

/// As much of a revision as tells two builds apart.
#[must_use]
pub fn short_revision(revision: &str) -> &str {
    match revision.char_indices().nth(SHORT_REVISION_CHARS) {
        Some((index, _)) => &revision[..index],
        None => revision,
    }
}

/// The upgrade document, whose field order is the key order it renders in.
#[derive(Debug, Serialize)]
struct UpgradeDocument<'a> {
    /// Which command wrote this.
    kind: &'static str,
    /// Why the upgrade could not be attempted.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
    /// The version that was running.
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<&'a str>,
    /// The newest version on the channel.
    #[serde(skip_serializing_if = "Option::is_none")]
    latest: Option<&'a str>,
    /// The channel the upgrade was taken from.
    #[serde(skip_serializing_if = "Option::is_none")]
    channel: Option<&'static str>,
    /// The channel the running build came from.
    #[serde(skip_serializing_if = "Option::is_none")]
    current_channel: Option<&'static str>,
    /// The revision the running build was cut at.
    #[serde(skip_serializing_if = "Option::is_none")]
    current_revision: Option<&'a str>,
    /// The revision the newest build was cut at.
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_revision: Option<&'a str>,
    /// What became of the upgrade.
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<&'static str>,
}

impl UpgradeDocument<'_> {
    /// Every field a failure leaves out.
    const fn empty() -> Self {
        Self {
            kind: "upgrade",
            error: None,
            current: None,
            latest: None,
            channel: None,
            current_channel: None,
            current_revision: None,
            latest_revision: None,
            status: None,
        }
    }
}

#[cfg(test)]
mod tests;
