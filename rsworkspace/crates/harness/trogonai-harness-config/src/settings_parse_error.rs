//! Why a settings file could not be read.
//!
//! The refusal sits apart from the reader so the parts of the file that parse
//! themselves, such as the language servers, can name it without depending on
//! the reader that calls them.

use crate::configured_provider::ParseError;
use crate::context_limits::ContextLimitError;
use crate::diagnostics::ConfigDiagnosticCause;
use crate::model_preferences::TooManyModelPreferencesError;
use crate::skill_authorities::SkillSymlinkAuthoritiesError;

/// Why a settings file could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettingsParseError {
    /// The file is not a JSON document at all.
    #[error("a settings file is JSON, and this is not")]
    NotJson,
    /// The file is JSON, but not an object.
    #[error("a settings file is a JSON object")]
    NotAnObject,
    /// A key holds a value of the wrong kind.
    #[error("`{key}` in a settings file is {expected}")]
    WrongType {
        /// The key that holds it.
        key: &'static str,
        /// What that key holds instead.
        expected: &'static str,
    },
    /// A key holds a value of the right kind that means nothing.
    #[error("`{key}` in a settings file does not name {expected}")]
    UnknownValue {
        /// The key that holds it.
        key: &'static str,
        /// What a value there would have to name.
        expected: &'static str,
    },
    /// The named model is not one a settings file may hold.
    #[error("`model` in a settings file does not name a model trogonai can run")]
    Model,
    /// The file still turns on a way of loading skills that no longer exists.
    #[error("skill_match_fuzzy is no longer something trogonai does")]
    RetiredSkillMatchFuzzy,
    /// The stated context limits are not limits the runtime can apply.
    #[error(transparent)]
    ContextLimits(#[from] ContextLimitError),
    /// A configured provider entry could not be parsed.
    #[error(transparent)]
    ConfiguredProvider(#[from] ParseError),
    /// The file lists more model preferences than the runtime can hold.
    #[error(transparent)]
    TooManyModelPreferences(#[from] TooManyModelPreferencesError),
    /// The directories symlinked skills may resolve into are not plain absolute directories.
    #[error(transparent)]
    SkillSymlinkAuthorities(#[from] SkillSymlinkAuthoritiesError),
}

impl SettingsParseError {
    /// What a session reports about a file it could not read.
    ///
    /// Most of what can go wrong in a settings file is reported the same way, because the file
    /// is shown to the person either way and the file says more about itself than a cause name
    /// could. The three that are singled out are the ones the runtime can say something useful about
    /// beyond pointing at the file.
    #[must_use]
    pub const fn cause(&self) -> ConfigDiagnosticCause {
        match self {
            Self::Model => ConfigDiagnosticCause::InvalidModelId,
            Self::RetiredSkillMatchFuzzy => ConfigDiagnosticCause::RetiredSkillMatchFuzzy,
            Self::ContextLimits(_) => ConfigDiagnosticCause::InvalidContextLimits,
            Self::SkillSymlinkAuthorities(_) => ConfigDiagnosticCause::InvalidSkillSymlinkAuthorities,
            _ => ConfigDiagnosticCause::MalformedSettings,
        }
    }
}
