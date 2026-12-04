//! Values a person configures, and the text they are configured from.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Which backend runs the session's commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackendKind {
    /// The sandboxed macOS backend.
    #[serde(rename = "macos")]
    MacOs,
    /// The hosted backend.
    #[serde(rename = "vercel")]
    Vercel,
    /// No sandbox: commands run as the person's own shell would run them.
    #[serde(rename = "just-bash")]
    JustBash,
    /// No backend, so no commands.
    #[serde(rename = "none")]
    None,
    /// Whichever backend the machine turns out to support.
    #[serde(rename = "auto")]
    Auto,
}

impl BackendKind {
    /// The spelling written back to configuration, which [`Self::from_str`]
    /// accepts.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Vercel => "vercel",
            Self::JustBash => "just-bash",
            Self::None => "none",
            Self::Auto => "auto",
        }
    }

    /// The name this backend is written under inside a permission identity.
    ///
    /// They are kept apart because an identity is matched against answers already stored, and a
    /// rule keyed under one spelling would silently stop matching if it were written under the
    /// other.
    #[must_use]
    pub const fn tag_name(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Vercel => "vercel",
            Self::JustBash => "just_bash",
            Self::None => "none",
            Self::Auto => "auto",
        }
    }
}

impl fmt::Display for BackendKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// A configured string that named no backend.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not a backend trogonai knows")]
pub struct UnknownBackendError(pub String);

impl FromStr for BackendKind {
    type Err = UnknownBackendError;

    /// Accepts the labels in any case, with surrounding whitespace.
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let trimmed = raw.trim_matches([' ', '\t', '\r', '\n']);
        for candidate in [Self::MacOs, Self::Vercel, Self::JustBash, Self::None, Self::Auto] {
            if trimmed.eq_ignore_ascii_case(candidate.label()) {
                return Ok(candidate);
            }
        }
        Err(UnknownBackendError(raw.to_owned()))
    }
}

/// Where the credential in use came from.
///
/// This is recorded so a session can say which of several credentials answered
/// for it, which matters when one of them stops working.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialSource {
    /// A workload identity token from the deployment environment.
    VercelOidcToken,
    /// An API key held in the environment.
    AiGatewayApiKey,
    /// The credential the runtime obtained by logging the person in.
    TrogonaiLogin,
    /// A key the person saved.
    StoredKey,
    /// A ChatGPT subscription the person is signed in to.
    ChatgptSubscription,
    /// A Grok subscription the person is signed in to.
    GrokSubscription,
    /// No local credential: the embedding host authorizes the request itself.
    ///
    /// This one exists only while a process is running. Nothing writes it down,
    /// because a stored session that claimed it would be claiming authority the
    /// next process has no way to hold.
    HostManaged,
    /// A credential resolved from a configured provider declaration.
    ///
    /// Like [`Self::HostManaged`], this names a runtime slot rather than a
    /// persisted credential source string.
    Configured,
}

impl CredentialSource {
    /// The name this source is written and read under.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::VercelOidcToken => "vercel_oidc_token",
            Self::AiGatewayApiKey => "ai_gateway_api_key",
            Self::TrogonaiLogin => "trogonai_login",
            Self::StoredKey => "stored_key",
            Self::ChatgptSubscription => "chatgpt_subscription",
            Self::GrokSubscription => "grok_subscription",
            Self::HostManaged => "host_managed",
            Self::Configured => "configured",
        }
    }

    /// Whether this source can outlive the process that observed it.
    #[must_use]
    pub fn is_persistable(self) -> bool {
        !matches!(self, Self::HostManaged | Self::Configured)
    }

    /// Reads a source named by something already running, host authority included.
    ///
    /// The counterpart for bytes read back from storage is [`FromStr`], which
    /// refuses [`Self::HostManaged`].
    #[must_use]
    pub fn from_runtime_label(raw: &str) -> Option<Self> {
        [
            Self::VercelOidcToken,
            Self::AiGatewayApiKey,
            Self::TrogonaiLogin,
            Self::StoredKey,
            Self::ChatgptSubscription,
            Self::GrokSubscription,
            Self::HostManaged,
            Self::Configured,
        ]
        .into_iter()
        .find(|candidate| raw == candidate.label())
    }
}

impl fmt::Display for CredentialSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// A persisted string that named no credential source.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not a credential source trogonai knows")]
pub struct UnknownCredentialSourceError(pub String);

impl FromStr for CredentialSource {
    type Err = UnknownCredentialSourceError;

    /// Accepts exactly the persisted names.
    ///
    /// Unlike a backend, this string is written by the runtime rather than by a person, so there is
    /// nothing to be lenient about. [`CredentialSource::HostManaged`] is refused here and
    /// accepted only by [`CredentialSource::from_runtime_label`].
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match Self::from_runtime_label(raw) {
            Some(source) if source.is_persistable() => Ok(source),
            _ => Err(UnknownCredentialSourceError(raw.to_owned())),
        }
    }
}

impl<'de> Deserialize<'de> for CredentialSource {
    /// Reads a stored source, which is the one place [`Self::HostManaged`] is
    /// not a source at all.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = <&str>::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

/// A rejected conversation language tag.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConversationLanguageError {
    /// The tag held nothing once its surrounding whitespace was removed.
    #[error("a conversation language must not be empty")]
    Empty,
    /// The tag was longer than any language tag the runtime stores.
    #[error("a conversation language must be at most {max} bytes, got {length}")]
    TooLong {
        /// How long the candidate was.
        length: usize,
        /// The most it could have been.
        max: usize,
    },
}

/// The language a conversation is being held in.
///
/// Mirrors `ConversationLanguage`, whose 24-byte inline buffer is a bound on
/// what a BCP 47 tag can be rather than a storage trick: a value longer than
/// that is not a mistyped tag, it is not a tag.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ConversationLanguage(String);

impl ConversationLanguage {
    /// The most a language tag can hold.
    pub const MAX_BYTES: usize = 24;

    /// The tag for a conversation whose language nobody has established.
    pub const UNDETERMINED: &'static str = "und";

    /// Accepts a tag, ignoring whitespace around it.
    ///
    /// # Errors
    ///
    /// Returns [`ConversationLanguageError`] when the trimmed tag is empty or
    /// longer than [`Self::MAX_BYTES`].
    pub fn new(tag: &str) -> Result<Self, ConversationLanguageError> {
        let trimmed = tag.trim_matches([' ', '\t', '\r', '\n']);
        if trimmed.is_empty() {
            return Err(ConversationLanguageError::Empty);
        }
        if trimmed.len() > Self::MAX_BYTES {
            return Err(ConversationLanguageError::TooLong {
                length: trimmed.len(),
                max: Self::MAX_BYTES,
            });
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// The tag itself.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the language is still the undetermined one.
    #[must_use]
    pub fn is_undetermined(&self) -> bool {
        self.0 == Self::UNDETERMINED
    }

    /// The label a session listing prints beside a turn count.
    ///
    /// Undetermined tags are omitted; script-only tags name the script; known language tags
    /// name the language; everything else is shown as stored.
    #[must_use]
    pub fn session_list_label(&self) -> Option<Cow<'_, str>> {
        let tag = self.as_str();
        if tag.eq_ignore_ascii_case(Self::UNDETERMINED) {
            return None;
        }

        if tag.len() > 4 && tag[..4].eq_ignore_ascii_case("und-") {
            let script = &tag[4..];
            return Some(Cow::Borrowed(undetermined_script_label(script).unwrap_or(tag)));
        }

        let primary = tag.split('-').next().unwrap_or(tag);
        Some(Cow::Borrowed(primary_language_label(primary).unwrap_or(tag)))
    }
}

fn undetermined_script_label(script: &str) -> Option<&'static str> {
    if script.eq_ignore_ascii_case("Latn") {
        return Some("Latin script");
    }
    if script.eq_ignore_ascii_case("Hani") {
        return Some("Han script");
    }
    if script.eq_ignore_ascii_case("Arab") {
        return Some("Arabic script");
    }
    if script.eq_ignore_ascii_case("Hebr") {
        return Some("Hebrew script");
    }
    if script.eq_ignore_ascii_case("Cyrl") {
        return Some("Cyrillic script");
    }
    if script.eq_ignore_ascii_case("Grek") {
        return Some("Greek script");
    }
    if script.eq_ignore_ascii_case("Deva") {
        return Some("Devanagari script");
    }
    if script.eq_ignore_ascii_case("Thai") {
        return Some("Thai script");
    }
    None
}

fn primary_language_label(primary: &str) -> Option<&'static str> {
    match () {
        _ if primary.eq_ignore_ascii_case("en") => Some("English"),
        _ if primary.eq_ignore_ascii_case("es") => Some("Spanish"),
        _ if primary.eq_ignore_ascii_case("fr") => Some("French"),
        _ if primary.eq_ignore_ascii_case("de") => Some("German"),
        _ if primary.eq_ignore_ascii_case("it") => Some("Italian"),
        _ if primary.eq_ignore_ascii_case("pt") => Some("Portuguese"),
        _ if primary.eq_ignore_ascii_case("ja") => Some("Japanese"),
        _ if primary.eq_ignore_ascii_case("ko") => Some("Korean"),
        _ if primary.eq_ignore_ascii_case("zh") => Some("Chinese"),
        _ if primary.eq_ignore_ascii_case("ar") => Some("Arabic"),
        _ if primary.eq_ignore_ascii_case("he") => Some("Hebrew"),
        _ if primary.eq_ignore_ascii_case("ru") => Some("Russian"),
        _ if primary.eq_ignore_ascii_case("el") => Some("Greek"),
        _ if primary.eq_ignore_ascii_case("hi") => Some("Hindi"),
        _ if primary.eq_ignore_ascii_case("th") => Some("Thai"),
        _ => None,
    }
}

impl Default for ConversationLanguage {
    /// The undetermined tag, which is what a conversation starts out in.
    fn default() -> Self {
        Self(Self::UNDETERMINED.to_owned())
    }
}

impl fmt::Display for ConversationLanguage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for ConversationLanguage {
    type Err = ConversationLanguageError;

    fn from_str(tag: &str) -> Result<Self, Self::Err> {
        Self::new(tag)
    }
}

impl TryFrom<String> for ConversationLanguage {
    type Error = ConversationLanguageError;

    fn try_from(tag: String) -> Result<Self, Self::Error> {
        Self::new(&tag)
    }
}

impl From<ConversationLanguage> for String {
    fn from(language: ConversationLanguage) -> Self {
        language.0
    }
}

/// A rejected reasoning effort name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EffortNameError {
    /// The name held nothing.
    #[error("a reasoning effort name must not be empty")]
    Empty,
    /// The name was longer than any provider's own.
    #[error("a reasoning effort name must be at most {max} bytes, got {length}")]
    TooLong {
        /// How long the candidate was.
        length: usize,
        /// The most it could have been.
        max: usize,
    },
    /// The name held something that cannot appear in a provider's vocabulary.
    #[error("a reasoning effort name may only hold letters, digits, `-`, `_` and `.`, got `{0}`")]
    Unnameable(String),
}

/// One provider's word for how hard to think.
///
/// Mirrors `ReasoningEffort.Name`. The vocabulary is the provider's rather than
/// The runtime's, so this is deliberately not an enum of `low`/`medium`/`high`: it is a
/// bounded string, restricted to what can appear in a slug so a configured
/// value cannot smuggle anything into a request body or a status line.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EffortName(String);

impl EffortName {
    /// The most a name can hold.
    pub const MAX_BYTES: usize = 64;

    /// Accepts a provider's name for an effort level.
    ///
    /// # Errors
    ///
    /// Returns [`EffortNameError`] when the name is empty, longer than
    /// [`Self::MAX_BYTES`], or holds anything but letters, digits, `-`, `_` and
    /// `.`.
    pub fn new(raw: &str) -> Result<Self, EffortNameError> {
        if raw.is_empty() {
            return Err(EffortNameError::Empty);
        }
        if raw.len() > Self::MAX_BYTES {
            return Err(EffortNameError::TooLong {
                length: raw.len(),
                max: Self::MAX_BYTES,
            });
        }
        if !raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return Err(EffortNameError::Unnameable(raw.to_owned()));
        }
        Ok(Self(raw.to_owned()))
    }

    /// The name itself.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EffortName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for EffortName {
    type Err = EffortNameError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::new(raw)
    }
}

impl TryFrom<String> for EffortName {
    type Error = EffortNameError;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::new(&raw)
    }
}

impl From<EffortName> for String {
    fn from(name: EffortName) -> Self {
        name.0
    }
}

/// How hard a model should think, when it offers the choice.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum ReasoningEffort {
    /// Whatever the model does when nobody says.
    #[default]
    Auto,
    /// A level the provider named.
    Named(EffortName),
}

impl ReasoningEffort {
    /// The most effort levels the runtime will list for one model.
    pub const MAX_OPTIONS: usize = 16;

    /// The spelling sent to the provider or written to configuration.
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Auto => "auto",
            Self::Named(name) => name.as_str(),
        }
    }

    /// The spelling shown to the person.
    ///
    /// Automatic effort reads as "default" here and as "auto" in
    /// [`Self::label`]: one is what a person recognizes in a menu, the other is
    /// what round-trips through configuration.
    #[must_use]
    pub fn display_label(&self) -> &str {
        match self {
            Self::Auto => "default",
            Self::Named(name) => name.as_str(),
        }
    }

    /// What to send the gateway, which is nothing when the model decides.
    #[must_use]
    pub fn gateway_value(&self) -> Option<&str> {
        match self {
            Self::Auto => None,
            Self::Named(name) => Some(name.as_str()),
        }
    }

    /// Whether this is the level the runtime picks when nobody has.
    #[must_use]
    pub fn is_default(&self) -> bool {
        matches!(self, Self::Auto)
    }
}

impl fmt::Display for ReasoningEffort {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

impl FromStr for ReasoningEffort {
    type Err = EffortNameError;

    /// Accepts the three spellings of automatic in any case, then any name.
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        if ["auto", "adaptive", "default"]
            .iter()
            .any(|spelling| raw.eq_ignore_ascii_case(spelling))
        {
            return Ok(Self::Auto);
        }
        Ok(Self::Named(EffortName::new(raw)?))
    }
}

impl TryFrom<String> for ReasoningEffort {
    type Error = EffortNameError;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        raw.parse()
    }
}

impl From<ReasoningEffort> for String {
    fn from(effort: ReasoningEffort) -> Self {
        effort.label().to_owned()
    }
}

#[cfg(test)]
mod tests;
