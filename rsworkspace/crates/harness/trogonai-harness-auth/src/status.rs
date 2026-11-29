//! What the runtime can say about how it is signed in, without saying the secret.
//!
//! Nothing here holds a token. That is the point of the type rather than an
//! accident of it, because every one of the three surfaces writes what it is
//! given somewhere a person can read, and one of them writes it to a file
//! attached to a bug report.

use crate::credential_failure::CredentialFailure;
use crate::credential_preparation::{preparation_error, preparation_failure_notice};
use crate::credential_types::{
    MISSING_CHATGPT_CREDENTIAL_MESSAGE, MISSING_CHATGPT_INTERACTIVE_CREDENTIAL_MESSAGE, MISSING_CREDENTIAL_MESSAGE,
    MISSING_GROK_CREDENTIAL_MESSAGE, MISSING_GROK_INTERACTIVE_CREDENTIAL_MESSAGE,
    MISSING_INTERACTIVE_CREDENTIAL_MESSAGE, StoredKeyReadStatus, TrogonaiLoginReadStatus, UNREADABLE_STORE_MESSAGE,
    source_label, source_refreshable,
};
use std::fmt::Write as _;
use trogonai_harness_types::CredentialSource;

mod constants;
pub use constants::MISSING_SOURCE_LABEL;
use constants::{SELECTED_STORED_KEY_UNREADABLE_CLI, SELECTED_STORED_KEY_UNREADABLE_INTERACTIVE, WRITE_CANNOT_FAIL};

/// Which of the two sets of instructions a person needs.
///
/// The words differ because the way in differs: a terminal is told to run
/// `trogonai-agent login`, and a session already running is told to type `/login`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingHelpSurface {
    /// A command run from a shell.
    Cli,
    /// A session already open.
    Interactive,
}

/// How the runtime is signed in, as much of it as is safe to show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthStatus {
    active_source: Option<CredentialSource>,
    required_source: Option<CredentialSource>,
    team: Option<String>,
    stored_key_status: StoredKeyReadStatus,
    trogonai_login_status: TrogonaiLoginReadStatus,
    failure: Option<CredentialFailure>,
    gateway_connected: bool,
    chatgpt_connected: bool,
    grok_connected: bool,
    expired: bool,
}

impl AuthStatus {
    /// Nothing has answered yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            active_source: None,
            required_source: None,
            team: None,
            stored_key_status: StoredKeyReadStatus::NotAttempted,
            trogonai_login_status: TrogonaiLoginReadStatus::NotAttempted,
            failure: None,
            gateway_connected: false,
            chatgpt_connected: false,
            grok_connected: false,
            expired: false,
        }
    }

    /// This source answered.
    #[must_use]
    pub const fn from_source(source: CredentialSource) -> Self {
        Self {
            active_source: Some(source),
            required_source: None,
            team: None,
            stored_key_status: StoredKeyReadStatus::NotAttempted,
            trogonai_login_status: TrogonaiLoginReadStatus::NotAttempted,
            failure: None,
            gateway_connected: false,
            chatgpt_connected: false,
            grok_connected: false,
            expired: false,
        }
    }

    /// Names the team the credential is used on behalf of.
    #[must_use]
    pub fn with_team(mut self, team: impl Into<String>) -> Self {
        self.team = Some(team.into());
        self
    }

    /// Records why the stored key was not the answer.
    #[must_use]
    pub const fn with_stored_key_status(mut self, status: StoredKeyReadStatus) -> Self {
        self.stored_key_status = status;
        self
    }

    /// Names the source a provider route expects when nothing answered.
    #[must_use]
    pub const fn with_required_source(mut self, source: Option<CredentialSource>) -> Self {
        self.required_source = source;
        self
    }

    /// Records why the signed-in session was not the answer.
    #[must_use]
    pub const fn with_trogonai_login_status(mut self, status: TrogonaiLoginReadStatus) -> Self {
        self.trogonai_login_status = status;
        self
    }

    /// Records the first source that failed while being asked.
    #[must_use]
    pub const fn with_failure(mut self, failure: Option<CredentialFailure>) -> Self {
        self.failure = failure;
        self
    }

    /// Records which credential families are present on this machine.
    #[must_use]
    pub const fn with_connection_flags(
        mut self,
        gateway_connected: bool,
        chatgpt_connected: bool,
        grok_connected: bool,
    ) -> Self {
        self.gateway_connected = gateway_connected;
        self.chatgpt_connected = chatgpt_connected;
        self.grok_connected = grok_connected;
        self
    }

    /// Marks the credential as past the moment it had to be refreshed.
    ///
    /// Separate from [`Self::refreshable`], which answers whether this kind of
    /// credential can be refreshed at all: a rejected API key is expired and
    /// not refreshable, and telling somebody only one of those sends them to
    /// the wrong command.
    #[must_use]
    pub const fn expired(mut self) -> Self {
        self.expired = true;
        self
    }

    /// Which source answered, if one did.
    #[must_use]
    pub const fn active_source(&self) -> Option<CredentialSource> {
        self.active_source
    }

    /// The team the credential is used on behalf of.
    #[must_use]
    pub fn team(&self) -> Option<&str> {
        self.team.as_deref()
    }

    /// Why the stored key was not the answer.
    #[must_use]
    pub const fn stored_key_status(&self) -> StoredKeyReadStatus {
        self.stored_key_status
    }

    /// The source a provider route expects when nothing answered.
    #[must_use]
    pub const fn required_source(&self) -> Option<CredentialSource> {
        self.required_source
    }

    /// Why the signed-in session was not the answer.
    #[must_use]
    pub const fn trogonai_login_status(&self) -> TrogonaiLoginReadStatus {
        self.trogonai_login_status
    }

    /// The first source that failed while being asked.
    #[must_use]
    pub const fn failure(&self) -> Option<CredentialFailure> {
        self.failure
    }

    /// Whether any gateway-family source is present on this machine.
    #[must_use]
    pub const fn gateway_connected(&self) -> bool {
        self.gateway_connected
    }

    /// Whether a Codex subscription session is present on this machine.
    #[must_use]
    pub const fn chatgpt_connected(&self) -> bool {
        self.chatgpt_connected
    }

    /// Whether a Grok subscription session is present on this machine.
    #[must_use]
    pub const fn grok_connected(&self) -> bool {
        self.grok_connected
    }

    /// Whether the credential is past the moment it had to be refreshed.
    #[must_use]
    pub const fn is_expired(&self) -> bool {
        self.expired
    }

    /// What a person is told the credential came from.
    #[must_use]
    pub const fn active_source_label(&self) -> &'static str {
        match self.active_source {
            Some(source) => source_label(source),
            None => MISSING_SOURCE_LABEL,
        }
    }

    /// Whether the credential can be renewed without asking anybody anything.
    #[must_use]
    pub const fn refreshable(&self) -> bool {
        match self.active_source {
            Some(source) => source_refreshable(source),
            None => false,
        }
    }

    /// What to do about not being signed in, when that is the situation.
    ///
    /// A store that could not be read gets its own sentence, because the four
    /// ways in the ordinary message lists are all things this person has
    /// possibly already done.
    #[must_use]
    pub fn missing_help(&self, surface: MissingHelpSurface) -> Option<&'static str> {
        if self.active_source.is_some() {
            return None;
        }
        if matches!(self.stored_key_status, StoredKeyReadStatus::Unavailable) {
            if self.required_source == Some(CredentialSource::StoredKey) {
                return Some(match surface {
                    MissingHelpSurface::Cli => SELECTED_STORED_KEY_UNREADABLE_CLI,
                    MissingHelpSurface::Interactive => SELECTED_STORED_KEY_UNREADABLE_INTERACTIVE,
                });
            }
            return Some(UNREADABLE_STORE_MESSAGE);
        }
        if let Some(failure) = self.failure
            && let Some(error) = preparation_error(failure)
            && let Some(notice) = preparation_failure_notice(error)
        {
            return Some(notice);
        }
        let automatic_help = match surface {
            MissingHelpSurface::Cli => MISSING_CREDENTIAL_MESSAGE,
            MissingHelpSurface::Interactive => MISSING_INTERACTIVE_CREDENTIAL_MESSAGE,
        };
        let Some(required_source) = self.required_source else {
            return Some(automatic_help);
        };
        Some(match required_source {
            CredentialSource::VercelOidcToken => {
                "VERCEL_OIDC_TOKEN is selected but unavailable. Set VERCEL_OIDC_TOKEN before starting trogonai; no other credential was selected."
            }
            CredentialSource::AiGatewayApiKey => {
                "AI_GATEWAY_API_KEY is selected but unavailable. Set AI_GATEWAY_API_KEY before starting trogonai; no other credential was selected."
            }
            CredentialSource::StoredKey => match surface {
                MissingHelpSurface::Cli => {
                    "A stored API key is selected but unavailable. Start trogonai and open /provider to choose an available credential; no other credential was selected."
                }
                MissingHelpSurface::Interactive => {
                    "A stored API key is selected but unavailable. Run /provider to choose an available credential; no other credential was selected."
                }
            },
            CredentialSource::TrogonaiLogin => match surface {
                MissingHelpSurface::Cli => {
                    if matches!(self.trogonai_login_status, TrogonaiLoginReadStatus::Unavailable) {
                        "The saved trogonai-agent login could not be loaded. Run trogonai-agent login to repair this source; no other credential was selected."
                    } else {
                        "trogonai-agent login is selected but unavailable. Run trogonai-agent login to reconnect; no other credential was selected."
                    }
                }
                MissingHelpSurface::Interactive => {
                    if matches!(self.trogonai_login_status, TrogonaiLoginReadStatus::Unavailable) {
                        "The saved trogonai-agent login could not be loaded. Run /login to repair this source; no other credential was selected."
                    } else {
                        "trogonai-agent login is selected but unavailable. Run /login to reconnect; no other credential was selected."
                    }
                }
            },
            CredentialSource::ChatgptSubscription => match surface {
                MissingHelpSurface::Cli => MISSING_CHATGPT_CREDENTIAL_MESSAGE,
                MissingHelpSurface::Interactive => MISSING_CHATGPT_INTERACTIVE_CREDENTIAL_MESSAGE,
            },
            CredentialSource::GrokSubscription => match surface {
                MissingHelpSurface::Cli => MISSING_GROK_CREDENTIAL_MESSAGE,
                MissingHelpSurface::Interactive => MISSING_GROK_INTERACTIVE_CREDENTIAL_MESSAGE,
            },
            CredentialSource::HostManaged => automatic_help,
            CredentialSource::Configured => {
                "A configured provider is selected but unavailable. Check the providers section of your settings; no other credential was selected."
            }
        })
    }

    /// The one line a doctor check prints about authentication.
    ///
    /// Not signed in is reported as the instructions rather than as a state,
    /// because a doctor report is read by somebody looking for what to do next.
    #[must_use]
    pub fn doctor_detail(&self) -> String {
        if let Some(help) = self.missing_help(MissingHelpSurface::Cli) {
            return String::from(help);
        }

        let mut out = String::new();
        write!(out, "{} is configured", self.active_source_label()).expect(WRITE_CANNOT_FAIL);
        if self.expired {
            out.push_str("; session expired");
        }
        write!(out, "; refreshable={}", self.refreshable()).expect(WRITE_CANNOT_FAIL);
        if let Some(team) = self.team() {
            write!(out, "; team={team}").expect(WRITE_CANNOT_FAIL);
        }
        out
    }
}

#[cfg(test)]
mod tests;
