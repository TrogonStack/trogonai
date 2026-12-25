//! Descriptive and reference value objects. None holds secret material: a
//! reference names where material lives, never the material.

use std::fmt;
use std::num::NonZeroU32;

use super::text::{TextFieldError, bounded_text};
use crate::constants::{
    LABEL_MAX_LEN, LAST_FOUR_LEN, MAX_WEBSITES, REF_MAX_LEN, USAGE_HINT_MAX_LEN, VARIABLE_NAME_MAX_LEN, WEBSITE_MAX_LEN,
};

macro_rules! text_value {
    ($(#[$meta:meta])* $name:ident, $field:literal, $max:expr) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            pub fn parse(raw: impl Into<String>) -> Result<Self, TextFieldError> {
                bounded_text($field, raw, $max).map(Self)
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

text_value!(
    /// Display label of an environment secret.
    Label,
    "label",
    LABEL_MAX_LEN
);
text_value!(
    /// Tells the agent when to use an item. Descriptive text, never material.
    UsageHint,
    "usage_hint",
    USAGE_HINT_MAX_LEN
);
text_value!(
    /// Names a secret version in the Secret Store. Opaque to the domain.
    SecretRef,
    "secret_ref",
    REF_MAX_LEN
);
text_value!(
    /// Names the card capture the Card Capture Processor holds. A handle, never
    /// card material.
    CaptureRef,
    "capture_ref",
    REF_MAX_LEN
);
text_value!(
    /// Names a card token at the payment processor. Opaque to the domain.
    ProcessorTokenRef,
    "processor_token_ref",
    REF_MAX_LEN
);
text_value!(
    /// Names a charge at the payment processor. Opaque to the domain.
    ProcessorChargeRef,
    "processor_charge_ref",
    REF_MAX_LEN
);
text_value!(
    /// Names the sandbox lease an environment secret was bound into.
    LeaseId,
    "lease_id",
    REF_MAX_LEN
);

/// Why a website host was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WebsiteError {
    #[error(transparent)]
    Text(#[from] TextFieldError),
    #[error("website '{raw}' is not a host name")]
    NotAHost { raw: String },
}

/// A website host a login may sign in to, such as `login.example.com`.
/// Normalized to lower case so two spellings of one host are one website.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Website(String);

impl Website {
    pub fn parse(raw: impl Into<String>) -> Result<Self, WebsiteError> {
        let raw = bounded_text("website", raw, WEBSITE_MAX_LEN)?;
        let host = raw.to_ascii_lowercase();
        let valid = host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
        if !valid {
            return Err(WebsiteError::NotAHost { raw });
        }
        Ok(Self(host))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Website {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why a website list was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WebsitesError {
    #[error("a login must name at least one website")]
    Empty,
    #[error("a login may name at most {max} websites")]
    TooMany { max: usize },
    #[error("website '{website}' is named twice")]
    Duplicate { website: Website },
    #[error(transparent)]
    Invalid(#[from] WebsiteError),
}

/// The non-empty, duplicate-free websites of one login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Websites(Vec<Website>);

impl Websites {
    pub fn parse<I, S>(raw: I) -> Result<Self, WebsitesError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut websites: Vec<Website> = Vec::new();
        for item in raw {
            let website = Website::parse(item)?;
            if websites.contains(&website) {
                return Err(WebsitesError::Duplicate { website });
            }
            websites.push(website);
            if websites.len() > MAX_WEBSITES {
                return Err(WebsitesError::TooMany { max: MAX_WEBSITES });
            }
        }
        if websites.is_empty() {
            return Err(WebsitesError::Empty);
        }
        Ok(Self(websites))
    }

    pub fn as_slice(&self) -> &[Website] {
        &self.0
    }

    pub fn contains(&self, website: &Website) -> bool {
        self.0.contains(website)
    }

    pub fn to_proto(&self) -> Vec<String> {
        self.0.iter().map(|website| website.0.clone()).collect()
    }
}

/// Why an environment variable name was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VariableNameError {
    #[error(transparent)]
    Text(#[from] TextFieldError),
    #[error(
        "variable name '{raw}' must start with a letter or underscore and hold only letters, digits and underscores"
    )]
    NotAnIdentifier { raw: String },
}

/// The name an environment secret is bound under, such as `OPENAI_API_KEY`.
/// Case is kept: environment variable names are case-sensitive.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VariableName(String);

impl VariableName {
    pub fn parse(raw: impl Into<String>) -> Result<Self, VariableNameError> {
        let raw = bounded_text("variable_name", raw, VARIABLE_NAME_MAX_LEN)?;
        let mut chars = raw.chars();
        let starts_ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
        if !starts_ok || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(VariableNameError::NotAnIdentifier { raw });
        }
        Ok(Self(raw))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for VariableName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why a secret version was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SecretVersionError {
    #[error("secret_version starts at 1")]
    Zero,
    #[error("secret_version is exhausted")]
    Exhausted,
}

/// The version of a secret in the Secret Store: 1 for the first write, one more
/// for each replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SecretVersion(NonZeroU32);

impl SecretVersion {
    pub const FIRST: Self = Self(NonZeroU32::MIN);

    pub fn new(value: u32) -> Result<Self, SecretVersionError> {
        NonZeroU32::new(value).map(Self).ok_or(SecretVersionError::Zero)
    }

    pub const fn get(self) -> u32 {
        self.0.get()
    }

    pub fn next(self) -> Result<Self, SecretVersionError> {
        self.0
            .get()
            .checked_add(1)
            .and_then(NonZeroU32::new)
            .map(Self)
            .ok_or(SecretVersionError::Exhausted)
    }
}

impl fmt::Display for SecretVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Why a last-four was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("last_four must be exactly {LAST_FOUR_LEN} digits")]
pub struct LastFourError;

/// The last four digits of a card number, the one card digit group the vault
/// may show.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LastFour(String);

impl LastFour {
    pub fn parse(raw: impl Into<String>) -> Result<Self, LastFourError> {
        let raw = raw.into();
        if raw.len() != LAST_FOUR_LEN || !raw.chars().all(|c| c.is_ascii_digit()) {
            return Err(LastFourError);
        }
        Ok(Self(raw))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for LastFour {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
