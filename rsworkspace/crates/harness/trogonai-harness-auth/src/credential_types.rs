//! The plain types a credential resolution is made of.
//!
//! They sit apart from the resolver so that the modules the resolver depends on can name
//! them without depending on it.

use trogonai_harness_host::SecretError;
use trogonai_harness_types::{Credential, CredentialSource, ProviderId, TeamId, UnixMillis};

use crate::oauth::OAuthError;
use crate::session::E2eOverrideError;
use crate::session_store::StoreError;

#[cfg(target_os = "macos")]
macro_rules! backend_label {
    () => {
        "macOS Keychain"
    };
}

#[cfg(not(target_os = "macos"))]
macro_rules! backend_label {
    () => {
        "profile file"
    };
}

mod constants;
pub use constants::{
    API_KEY_VARIABLE, HOST_MANAGED_AUTH_MESSAGE, MISSING_CHATGPT_CREDENTIAL_MESSAGE,
    MISSING_CHATGPT_INTERACTIVE_CREDENTIAL_MESSAGE, MISSING_CONFIGURED_CREDENTIAL_MESSAGE, MISSING_CREDENTIAL_MESSAGE,
    MISSING_GROK_CREDENTIAL_MESSAGE, MISSING_GROK_INTERACTIVE_CREDENTIAL_MESSAGE,
    MISSING_INTERACTIVE_CREDENTIAL_MESSAGE, OIDC_TOKEN_VARIABLE, STORED_KEY_BACKEND_LABEL, UNREADABLE_STORE_MESSAGE,
};

/// What the runtime says at the command line when `provider`'s route has no credential.
///
/// A subscription route names the login it wants, and a configured provider points at its
/// settings, because `trogonai-agent login` alone signs in to the gateway and would leave
/// the route no better off.
#[must_use]
pub const fn missing_credential_message(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::Codex => MISSING_CHATGPT_CREDENTIAL_MESSAGE,
        ProviderId::Grok => MISSING_GROK_CREDENTIAL_MESSAGE,
        ProviderId::Gateway => MISSING_CREDENTIAL_MESSAGE,
        ProviderId::Configured(_) => MISSING_CONFIGURED_CREDENTIAL_MESSAGE,
    }
}

/// Whether this process holds credentials itself or leaves that to the host.
///
/// Written as `host-managed` on the wire; the underscore spelling is refused so a config that
/// meant the host cannot silently become a local login.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthMode {
    /// The runtime resolves and stores credentials locally.
    #[default]
    Local,
    /// The embedding host authorizes every request; the runtime never sees a secret.
    HostManaged,
}

/// A configured auth mode that was not `local` or `host-managed`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not an auth mode trogonai knows")]
pub struct AuthModeError(pub String);

impl AuthMode {
    /// Parses a process-level auth mode.
    ///
    /// `None` and `"local"` are local. Only the hyphenated `host-managed`
    /// spelling selects the host; `"host_managed"` is refused.
    ///
    /// # Errors
    ///
    /// [`AuthModeError`] when the value is present and not one of the two
    /// accepted spellings.
    pub fn parse(value: Option<&str>) -> Result<Self, AuthModeError> {
        let Some(raw) = value else {
            return Ok(Self::Local);
        };
        if raw == "local" {
            return Ok(Self::Local);
        }
        if raw == "host-managed" {
            return Ok(Self::HostManaged);
        }
        Err(AuthModeError(raw.to_owned()))
    }
}

/// Whether an expired session is refreshed on the way past it.
///
/// Both modes resolve the same sources in the same order. A diagnostic reads
/// with [`LoadMode::Stored`] because it must not rewrite the session file or
/// make a request while reporting on what is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadMode {
    /// Read what is stored, and refresh nothing.
    Stored,
    /// Refresh a session that has expired.
    RefreshIfNeeded,
}

/// Whether a refresh happens because it is due or because it was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrogonaiLoginRefresh {
    /// Refresh only an expired session.
    IfNeeded,
    /// Refresh whatever is there.
    Force,
}

/// Why a resolution came back without a stored key.
///
/// This says why the store was silent, so it means nothing when the store
/// answered: a resolution holding a stored key reports
/// [`StoredKeyReadStatus::NotAttempted`], because no attempt failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StoredKeyReadStatus {
    /// The store was never asked, because something earlier answered or because
    /// stored credentials are turned off.
    #[default]
    NotAttempted,
    /// The store was asked and holds nothing.
    NotFound,
    /// The store was asked and could not answer.
    Unavailable,
}

/// Why the trogonai-agent login produced no credential.
///
/// Only meaningful once resolution has reached the trogonai-login step and it stayed
/// silent. [`Self::Unavailable`] means the session could not be loaded or its
/// refresh failed, which is different from having no session at all: the login
/// exists and may still be repairable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrogonaiLoginReadStatus {
    /// Resolution never reached the trogonai-login step, or an earlier source answered.
    #[default]
    NotAttempted,
    /// There is no signed-in session.
    Absent,
    /// The session could not be loaded or refreshed.
    Unavailable,
}

/// A named source that failed while being loaded during resolution.
///
/// Precedence swallows the failure so a later source can still answer; this is
/// what keeps the reason around when nothing else does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadFailure {
    /// Which source failed.
    pub source: CredentialSource,
    /// Why it failed.
    pub error: CredentialError,
}

/// What one resolution found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Resolution {
    /// The credential to use, if any source had one.
    pub credential: Option<SelectedCredential>,
    /// Why the stored key was not the answer.
    pub stored_key_status: StoredKeyReadStatus,
    /// Why the signed-in session was not the answer.
    pub trogonai_login_status: TrogonaiLoginReadStatus,
    /// The first source that failed while being asked, when one did.
    pub failure: Option<LoadFailure>,
}

/// A credential, where it came from, and when it stops being usable.
///
/// Here the token is a [`trogonai_harness_types::Credential`] and this is what the resolver
/// selected: a token plus the answers a request needs about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedCredential {
    /// The token itself.
    pub token: Credential,
    /// Which source produced it.
    pub source: CredentialSource,
    /// The account a subscription credential speaks for, when it named one.
    pub account_id: Option<String>,
    /// The team the session named by id, when it named one.
    pub team_id: Option<String>,
    /// The team the session named by slug, when it named one.
    pub team_slug: Option<String>,
    /// The moment after which this credential has to be refreshed.
    pub refresh_after: Option<UnixMillis>,
}

impl SelectedCredential {
    /// A credential from a source that has no team, no account and never expires.
    #[must_use]
    pub const fn new(token: Credential, source: CredentialSource) -> Self {
        Self {
            token,
            source,
            account_id: None,
            team_id: None,
            team_slug: None,
            refresh_after: None,
        }
    }

    /// The team a gateway request is made on behalf of.
    ///
    /// The id wins over the slug, because a slug is renamed and an id is not.
    #[must_use]
    pub fn gateway_team(&self) -> Option<&str> {
        self.team_id.as_deref().or(self.team_slug.as_deref())
    }

    /// The account a subscription request is made on behalf of.
    #[must_use]
    pub fn account_id(&self) -> Option<&str> {
        self.account_id.as_deref()
    }

    /// The team a person is shown.
    #[must_use]
    pub fn display_team(&self) -> Option<&str> {
        self.team_slug.as_deref().or(self.team_id.as_deref())
    }

    /// Whether this credential has to be refreshed before it is used again.
    #[must_use]
    pub fn needs_refresh_at(&self, now: UnixMillis) -> bool {
        self.refresh_after.is_some_and(|deadline| deadline <= now)
    }
}

/// Why a request may only ask for what is public.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogPublicOnly {
    /// No source held a credential.
    NoCredential,
    /// A signed-in session named no usable team, so there is nothing to ask on
    /// behalf of.
    TrogonaiLoginTeamRequired,
    /// A signed-in session has to be refreshed first.
    TrogonaiLoginRefreshRequired,
    /// A refreshable credential has to be refreshed before it is sent.
    CredentialRefreshRequired(CredentialSource),
    /// Refreshing the credential from this source failed.
    CredentialRefreshFailed(CredentialSource),
    /// The credential from this source was sent and refused.
    AuthenticatedCredentialRejected(CredentialSource),
    /// A Codex subscription is required and none is available.
    ChatgptSubscription,
    /// A Grok subscription is required and none is available.
    GrokSubscription,
}

impl CatalogPublicOnly {
    /// The source this state is about, when it is about one.
    #[must_use]
    pub const fn credential_source(self) -> Option<CredentialSource> {
        match self {
            Self::NoCredential => None,
            Self::TrogonaiLoginTeamRequired | Self::TrogonaiLoginRefreshRequired => {
                Some(CredentialSource::TrogonaiLogin)
            }
            Self::CredentialRefreshRequired(source)
            | Self::CredentialRefreshFailed(source)
            | Self::AuthenticatedCredentialRejected(source) => Some(source),
            Self::ChatgptSubscription => Some(CredentialSource::ChatgptSubscription),
            Self::GrokSubscription => Some(CredentialSource::GrokSubscription),
        }
    }

    /// Which state this is, without what it is about.
    #[must_use]
    pub const fn reason(self) -> CatalogPublicOnlyReason {
        match self {
            Self::NoCredential => CatalogPublicOnlyReason::NoCredential,
            Self::TrogonaiLoginTeamRequired => CatalogPublicOnlyReason::TrogonaiLoginTeamRequired,
            Self::TrogonaiLoginRefreshRequired => CatalogPublicOnlyReason::TrogonaiLoginRefreshRequired,
            Self::CredentialRefreshRequired(_) => CatalogPublicOnlyReason::CredentialRefreshRequired,
            Self::CredentialRefreshFailed(_) => CatalogPublicOnlyReason::CredentialRefreshFailed,
            Self::AuthenticatedCredentialRejected(_) => CatalogPublicOnlyReason::AuthenticatedCredentialRejected,
            Self::ChatgptSubscription => CatalogPublicOnlyReason::ChatgptSubscription,
            Self::GrokSubscription => CatalogPublicOnlyReason::GrokSubscription,
        }
    }
}

/// Which public-only state a decision is in.
///
/// The tag on its own, because that is what a catalog result and a rendered
/// notice keep: they say why the models on offer are the public ones, and the
/// source is already recorded beside them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogPublicOnlyReason {
    /// [`CatalogPublicOnly::NoCredential`].
    NoCredential,
    /// [`CatalogPublicOnly::TrogonaiLoginTeamRequired`].
    TrogonaiLoginTeamRequired,
    /// [`CatalogPublicOnly::TrogonaiLoginRefreshRequired`].
    TrogonaiLoginRefreshRequired,
    /// [`CatalogPublicOnly::CredentialRefreshRequired`].
    CredentialRefreshRequired,
    /// [`CatalogPublicOnly::CredentialRefreshFailed`].
    CredentialRefreshFailed,
    /// [`CatalogPublicOnly::AuthenticatedCredentialRejected`].
    AuthenticatedCredentialRejected,
    /// [`CatalogPublicOnly::ChatgptSubscription`].
    ChatgptSubscription,
    /// [`CatalogPublicOnly::GrokSubscription`].
    GrokSubscription,
}

/// Whether an authenticated catalog request was chosen by the person or by
/// automatic precedence.
///
/// An explicit choice does not fall back to public models after a rejection:
/// the person named a credential, and a different billing boundary must not be
/// substituted for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CatalogAuthority {
    /// The credential was selected by walking source precedence.
    #[default]
    Automatic,
    /// The person chose this credential as the authority for the request.
    Explicit,
}

/// One model-catalog request's authorization, borrowed from the credential it
/// was decided from.
///
/// Here the variant is that guarantee, so the source is the one [`CredentialSource`] everything
/// else already speaks. [`Self::HostManaged`] is authenticated without local headers: the
/// embedding host authorizes the request and the runtime never sees how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogAccess<'a> {
    /// Ask only for what is public, for this reason.
    PublicOnly(CatalogPublicOnly),
    /// Authenticate, with exactly these values and no others.
    Authenticated {
        /// Which credential answered.
        source: CredentialSource,
        /// The credential the request may send.
        credential: &'a Credential,
        /// The team the request is made on behalf of.
        team_context: Option<&'a str>,
        /// The account a subscription request is made on behalf of.
        account_id: Option<&'a str>,
        /// Whether the person chose this credential or precedence did.
        authority: CatalogAuthority,
    },
    /// The host authorizes the request; the runtime sends no local credential headers.
    HostManaged,
}

impl<'a> CatalogAccess<'a> {
    /// Which source this decision is about, when it is about one.
    #[must_use]
    pub const fn credential_source(self) -> Option<CredentialSource> {
        match self {
            Self::PublicOnly(access) => access.credential_source(),
            Self::Authenticated { source, .. } => Some(source),
            Self::HostManaged => Some(CredentialSource::HostManaged),
        }
    }

    /// Why this request may only ask for what is public.
    #[must_use]
    pub const fn public_only_reason(self) -> Option<CatalogPublicOnlyReason> {
        match self.public_only() {
            Some(access) => Some(access.reason()),
            None => None,
        }
    }

    /// The public-only state, when the request is in one.
    #[must_use]
    pub const fn public_only(self) -> Option<CatalogPublicOnly> {
        match self {
            Self::PublicOnly(access) => Some(access),
            Self::Authenticated { .. } | Self::HostManaged => None,
        }
    }

    /// What to retry as after the credential was sent and refused.
    ///
    /// `None` for a request that was already public-only, host-managed, an
    /// explicit authority choice, or a subscription: those must not silently
    /// cross a billing boundary.
    #[must_use]
    pub const fn public_fallback_after_rejection(self) -> Option<Self> {
        match self {
            Self::PublicOnly(_) | Self::HostManaged => None,
            Self::Authenticated { source, authority, .. } => {
                if matches!(authority, CatalogAuthority::Explicit)
                    || matches!(
                        source,
                        CredentialSource::ChatgptSubscription | CredentialSource::GrokSubscription
                    )
                {
                    None
                } else {
                    Some(Self::PublicOnly(CatalogPublicOnly::AuthenticatedCredentialRejected(
                        source,
                    )))
                }
            }
        }
    }

    /// Marks this decision as an explicit authority choice.
    ///
    /// Public-only and host-managed decisions are unchanged: there is no
    /// credential authority to make explicit.
    #[must_use]
    pub const fn with_explicit_authority(self) -> Self {
        match self {
            Self::PublicOnly(access) => Self::PublicOnly(access),
            Self::Authenticated {
                source,
                credential,
                team_context,
                account_id,
                ..
            } => Self::Authenticated {
                source,
                credential,
                team_context,
                account_id,
                authority: CatalogAuthority::Explicit,
            },
            Self::HostManaged => Self::HostManaged,
        }
    }

    /// The credential this request is authorized to send.
    #[must_use]
    pub const fn authorization_credential(self) -> Option<&'a Credential> {
        match self {
            Self::PublicOnly(_) | Self::HostManaged => None,
            Self::Authenticated { credential, .. } => Some(credential),
        }
    }

    /// The team this request is authorized to name.
    ///
    /// An empty team is no team, so a session that carried an empty string does
    /// not turn into a query parameter with nothing in it.
    #[must_use]
    pub fn team_context(self) -> Option<&'a str> {
        match self {
            Self::PublicOnly(_) | Self::HostManaged => None,
            Self::Authenticated { team_context, .. } => team_context.filter(|team| !team.is_empty()),
        }
    }

    /// The account this request is authorized to name.
    ///
    /// An empty account is no account, matching [`Self::team_context`].
    #[must_use]
    pub fn account_id(self) -> Option<&'a str> {
        match self {
            Self::PublicOnly(_) | Self::HostManaged => None,
            Self::Authenticated { account_id, .. } => account_id.filter(|account| !account.is_empty()),
        }
    }
}

/// What a catalog request may do with the credential that was selected.
#[must_use]
pub fn catalog_access_at(credential: Option<&SelectedCredential>, now: UnixMillis) -> CatalogAccess<'_> {
    let Some(selected) = credential else {
        return CatalogAccess::PublicOnly(CatalogPublicOnly::NoCredential);
    };
    if selected.source == CredentialSource::TrogonaiLogin && selected.needs_refresh_at(now) {
        return CatalogAccess::PublicOnly(CatalogPublicOnly::TrogonaiLoginRefreshRequired);
    }
    if source_refreshable(selected.source) && selected.needs_refresh_at(now) {
        return CatalogAccess::PublicOnly(CatalogPublicOnly::CredentialRefreshRequired(selected.source));
    }
    catalog_access_for_credential_and_account(
        Some(selected.source),
        &selected.token,
        selected.gateway_team(),
        selected.account_id(),
    )
}

/// What a catalog request may do once refreshing the credential has failed.
#[must_use]
pub const fn catalog_access_after_refresh_failure(source: CredentialSource) -> CatalogAccess<'static> {
    CatalogAccess::PublicOnly(CatalogPublicOnly::CredentialRefreshFailed(source))
}

/// What a catalog request may do with a credential a caller already holds.
///
/// A signed-in session has to name a team the gateway would accept, because that
/// credential is only good for one, and a team that would need percent-encoding
/// is not one: sending it would ask for a team that does not exist.
#[must_use]
pub fn catalog_access_for_credential<'a>(
    source: Option<CredentialSource>,
    credential: &'a Credential,
    team_context: Option<&'a str>,
) -> CatalogAccess<'a> {
    catalog_access_for_credential_and_account(source, credential, team_context, None)
}

/// What a catalog request may do, including a subscription account identifier.
#[must_use]
pub fn catalog_access_for_credential_and_account<'a>(
    source: Option<CredentialSource>,
    credential: &'a Credential,
    team_context: Option<&'a str>,
    account_id: Option<&'a str>,
) -> CatalogAccess<'a> {
    let Some(source) = source else {
        return CatalogAccess::PublicOnly(CatalogPublicOnly::NoCredential);
    };
    if source == CredentialSource::HostManaged {
        return CatalogAccess::HostManaged;
    }
    if source == CredentialSource::TrogonaiLogin {
        let named_team = team_context.is_some_and(|team| TeamId::parse(team).is_ok());
        if !named_team {
            return CatalogAccess::PublicOnly(CatalogPublicOnly::TrogonaiLoginTeamRequired);
        }
    }
    let team_context = match source {
        CredentialSource::ChatgptSubscription | CredentialSource::GrokSubscription => None,
        _ => team_context,
    };
    let account_id = match source {
        CredentialSource::GrokSubscription => account_id,
        _ => None,
    };
    CatalogAccess::Authenticated {
        source,
        credential,
        team_context,
        account_id,
        authority: CatalogAuthority::Automatic,
    }
}

/// What a person is told the source of a credential is.
#[must_use]
pub const fn source_label(source: CredentialSource) -> &'static str {
    match source {
        CredentialSource::VercelOidcToken => OIDC_TOKEN_VARIABLE,
        CredentialSource::AiGatewayApiKey => API_KEY_VARIABLE,
        CredentialSource::TrogonaiLogin => "trogonai-agent login",
        CredentialSource::StoredKey => concat!("stored API key (", backend_label!(), ")"),
        CredentialSource::ChatgptSubscription => "Codex subscription",
        CredentialSource::GrokSubscription => "Grok subscription",
        CredentialSource::HostManaged => "host managed",
        CredentialSource::Configured => "configured provider",
    }
}

/// Whether a credential from this source can be renewed without asking the
/// person to sign in again.
#[must_use]
pub const fn source_refreshable(source: CredentialSource) -> bool {
    matches!(
        source,
        CredentialSource::TrogonaiLogin | CredentialSource::ChatgptSubscription | CredentialSource::GrokSubscription
    )
}

/// Why a credential could not be produced.
///
/// During precedence resolution those failures land on [`Resolution::failure`] instead of
/// aborting the walk.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CredentialError {
    /// The session file could not be read, locked or replaced.
    #[error(transparent)]
    Session(#[from] StoreError),
    /// The stored key could not be read.
    #[error(transparent)]
    Secrets(#[from] SecretError),
    /// The issuer would not renew the grant.
    #[error(transparent)]
    OAuth(#[from] OAuthError),
    /// An end-to-end issuer override named an endpoint outside the loopback.
    #[error(transparent)]
    Issuer(#[from] E2eOverrideError),
    /// A refreshable source's storage cannot be asked right now.
    #[error("credential storage is unavailable")]
    StorageUnavailable,
    /// The issuer renewed the grant without a usable refresh token.
    #[error("the issuer did not return a refresh token")]
    NoRefreshToken,
    /// A rejected refresh left the session's cleanup uncertain.
    #[error("the rejected session may still be stored")]
    SessionCleanupUncertain,
    /// The account behind a renewed credential no longer matches the session.
    #[error("the credential account changed")]
    AccountChanged,
}

impl CredentialError {
    /// The short name a trace line records.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Session(error) => error.name(),
            Self::Secrets(_) => "StoredKeyUnreadable",
            Self::OAuth(error) => match error {
                OAuthError::InvalidGrant => "InvalidGrant",
                OAuthError::AccessDenied => "AccessDenied",
                OAuthError::ExpiredToken => "ExpiredToken",
                OAuthError::InvalidClient => "InvalidClient",
                OAuthError::InvalidResponse => "InvalidOAuthResponse",
                _ => "OAuthRequestFailed",
            },
            Self::Issuer(_) => "InvalidE2EOAuthEndpoint",
            Self::StorageUnavailable => "CredentialStorageUnavailable",
            Self::NoRefreshToken => "NoRefreshToken",
            Self::SessionCleanupUncertain => "OAuthSessionCleanupUncertain",
            Self::AccountChanged => "ChatGptAccountChanged",
        }
    }
}
