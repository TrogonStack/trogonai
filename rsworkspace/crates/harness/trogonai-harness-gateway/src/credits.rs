//! What is left on the account, as the gateway reported it.

use std::fmt::Write as _;

use async_trait::async_trait;
use serde::Serialize;
use trogonai_harness_types::{Credential, OutputFormat, TeamId};

mod constants;
use constants::CREDITS_UNAVAILABLE;

/// The fields the runtime knows how to name, when the gateway sent them.
///
/// All three are optional independently: a gateway that reports a balance
/// without a plan is reporting what it has, and the runtime prints what it was given.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Credits<'a> {
    /// What is left.
    pub balance: Option<&'a str>,
    /// What has been spent.
    pub used: Option<&'a str>,
    /// Which plan the account is on.
    pub plan: Option<&'a str>,
}

impl Credits<'_> {
    /// Whether the gateway named none of the three.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.balance.is_none() && self.used.is_none() && self.plan.is_none()
    }
}

/// An answer about an account's credits, ready to be rendered.
///
/// The shadowing is the shape here, so a snapshot cannot be built that says two things at once
/// and leaves the renderer to pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreditsSnapshot<'a> {
    /// The gateway could not be asked, or would not say.
    Failed {
        /// What to tell the person who asked.
        message: &'a str,
    },
    /// The gateway answered.
    Reported {
        /// The fields the runtime recognised in the answer.
        credits: Credits<'a>,
        /// The answer as it arrived, shown when the runtime recognised nothing in it.
        raw_json: Option<&'a str>,
    },
}

impl<'a> CreditsSnapshot<'a> {
    /// An answer the runtime never got.
    #[must_use]
    pub const fn failed(message: &'a str) -> Self {
        Self::Failed { message }
    }

    /// An answer the runtime read.
    #[must_use]
    pub const fn reported(credits: Credits<'a>) -> Self {
        Self::Reported {
            credits,
            raw_json: None,
        }
    }

    /// Keeps the body, to show if the runtime recognised nothing in it.
    #[must_use]
    pub const fn with_raw_json(self, raw_json: &'a str) -> Self {
        match self {
            Self::Failed { message } => Self::Failed { message },
            Self::Reported { credits, .. } => Self::Reported {
                credits,
                raw_json: Some(raw_json),
            },
        }
    }

    /// Renders whichever way the caller asked for.
    #[must_use]
    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }

    /// The `[credits]`-prefixed lines a command prints.
    #[must_use]
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        let (credits, raw_json) = match self {
            Self::Failed { message } => {
                let _ = writeln!(out, "[credits] error: {message}");
                return out;
            }
            Self::Reported { credits, raw_json } => (credits, raw_json),
        };

        if let Some(balance) = credits.balance {
            let _ = writeln!(out, "[credits] balance={balance}");
        }
        if let Some(used) = credits.used {
            let _ = writeln!(out, "[credits] used={used}");
        }
        if let Some(plan) = credits.plan {
            let _ = writeln!(out, "[credits] plan={plan}");
        }
        if credits.is_empty() {
            match raw_json {
                Some(raw) => {
                    let _ = writeln!(out, "[credits] {raw}");
                }
                None => out.push_str("[credits] no data returned by gateway\n"),
            }
        }
        out
    }

    /// The same answer inside a panel, where the prefix would be noise.
    #[must_use]
    pub fn render_interactive_body(&self) -> String {
        let (credits, raw_json) = match self {
            Self::Failed { message } => return (*message).to_owned(),
            Self::Reported { credits, raw_json } => (credits, raw_json),
        };

        let mut out = String::new();
        for field in [
            ("balance", credits.balance),
            ("used", credits.used),
            ("plan", credits.plan),
        ] {
            let (name, Some(value)) = field else { continue };
            if !out.is_empty() {
                out.push('\n');
            }
            let _ = write!(out, "{name}={value}");
        }
        if credits.is_empty() {
            out.push_str(raw_json.unwrap_or("no data returned by gateway"));
        }
        out
    }

    /// The raw body is not in it. A script reading this document asked for
    /// fields it can address, and handing it a body the runtime could not read under a
    /// key that usually holds one it could is worse than three nulls saying
    /// plainly that there was nothing to report.
    #[must_use]
    pub fn render_json(&self) -> String {
        let document = match self {
            Self::Failed { message } => {
                #[expect(clippy::expect_used, reason = "a struct of two strings always serializes as JSON")]
                return serde_json::to_string(&FailedJson {
                    kind: "credits",
                    error: message,
                })
                .expect("a message serializes");
            }
            Self::Reported { credits, .. } => CreditsJson {
                kind: "credits",
                balance: credits.balance,
                used: credits.used,
                plan: credits.plan,
            },
        };
        #[expect(
            clippy::expect_used,
            reason = "a struct of a string and three optional strings always serializes as JSON"
        )]
        let encoded = serde_json::to_string(&document).expect("three optional strings serialize");
        encoded
    }
}

/// An answer the runtime never got, as a script reads it.
#[derive(Debug, Serialize)]
struct FailedJson<'a> {
    /// Which snapshot this is.
    kind: &'static str,
    /// Why there is nothing to report.
    error: &'a str,
}

/// An answer the runtime got, as a script reads it.
#[derive(Debug, Serialize)]
struct CreditsJson<'a> {
    /// Which snapshot this is.
    kind: &'static str,
    /// What is left, when the gateway said.
    balance: Option<&'a str>,
    /// What has been spent, when the gateway said.
    used: Option<&'a str>,
    /// Which plan the account is on, when the gateway said.
    plan: Option<&'a str>,
}

/// Whose credits to look up.
///
/// Both are values here, because a credential that is not a credential and a team that is not a
/// team are the two ways this lookup silently answers about the wrong account.
#[derive(Debug, Clone, Copy)]
pub struct CreditsRequest<'a> {
    /// The credential to ask with, when there is one.
    pub credential: Option<&'a Credential>,
    /// The account to ask about, when it is not the credential's own.
    pub tenant: Option<&'a TeamId>,
}

/// An answer to a credits lookup, owning what it reports.
///
/// [`CreditsSnapshot`] borrows, because a rendering happens where the answer is held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreditsReport {
    /// The gateway could not be asked, or would not say.
    Failed(String),
    /// The gateway answered.
    Reported {
        /// What is left, when the gateway said.
        balance: Option<String>,
        /// What has been spent, when the gateway said.
        used: Option<String>,
        /// Which plan the account is on, when the gateway said.
        plan: Option<String>,
        /// The answer as it arrived, when the runtime recognised nothing in it.
        raw_json: Option<String>,
    },
}

impl CreditsReport {
    /// An answer the runtime never got.
    #[must_use]
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }

    /// The report as something to render.
    #[must_use]
    pub fn snapshot(&self) -> CreditsSnapshot<'_> {
        match self {
            Self::Failed(message) => CreditsSnapshot::failed(message),
            Self::Reported {
                balance,
                used,
                plan,
                raw_json,
            } => CreditsSnapshot::Reported {
                credits: Credits {
                    balance: balance.as_deref(),
                    used: used.as_deref(),
                    plan: plan.as_deref(),
                },
                raw_json: raw_json.as_deref(),
            },
        }
    }
}

/// Whoever can look up what is left on an account.
///
/// There is no error to return. Every way this can go wrong is something to
/// show the person who asked, so a failure comes back as a report rather than
/// as a refusal the caller has to turn into one.
#[async_trait]
pub trait CreditsSource: Send + Sync {
    /// Looks up the credits for one account.
    ///
    /// Named for the question rather than for the verb `fetch`, because one
    /// type answers this and the catalog question both, and a caller holding it
    /// should not have to say which trait it meant.
    async fn look_up(&self, request: &CreditsRequest<'_>) -> CreditsReport;
}

/// What a route with no credits to report says when asked.
///
/// A route that fronts a subscription has no balance to show, and a person who asked still gets
/// an answer rather than a blank panel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoCredits;

#[async_trait]
impl CreditsSource for NoCredits {
    async fn look_up(&self, _request: &CreditsRequest<'_>) -> CreditsReport {
        CreditsReport::failed(CREDITS_UNAVAILABLE)
    }
}

#[cfg(test)]
mod tests;
