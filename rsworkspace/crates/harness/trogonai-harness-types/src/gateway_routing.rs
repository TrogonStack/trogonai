//! Which gateway backends a request may be served by, and which one served it.

pub use crate::constants::{MAX_PROVIDER_ORDER_ENTRIES, MAX_PROVIDER_SLUG_BYTES, MAX_SERVED_PROVIDER_BYTES};
use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::ProviderId;

/// Why a routing list was refused.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProviderRoutingError {
    /// A slug is empty, too long, or holds something other than letters,
    /// digits and dashes after a leading letter or digit.
    #[error(
        "a gateway provider is 1 to {MAX_PROVIDER_SLUG_BYTES} letters, digits or dashes, starting with a letter or digit"
    )]
    Slug,
    /// The list names more providers than the gateway is asked to try.
    #[error("a gateway provider list names at most {MAX_PROVIDER_ORDER_ENTRIES} providers")]
    TooMany,
    /// The list names one provider twice.
    #[error("`{0}` is named twice in the gateway provider list")]
    Duplicate(String),
}

/// One gateway provider identifier, such as `bedrock` or `vertexAnthropic`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProviderSlug(String);

impl ProviderSlug {
    /// The slug `raw` spells, exactly as written.
    ///
    /// # Errors
    ///
    /// [`ProviderRoutingError::Slug`] when `raw` is not a gateway provider
    /// identifier. Case is kept, because the gateway's own slugs mix it.
    pub fn parse(raw: &str) -> Result<Self, ProviderRoutingError> {
        let bytes = raw.as_bytes();
        let valid = !bytes.is_empty()
            && bytes.len() <= MAX_PROVIDER_SLUG_BYTES
            && bytes[0].is_ascii_alphanumeric()
            && bytes.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-');
        if valid {
            Ok(Self(raw.to_owned()))
        } else {
            Err(ProviderRoutingError::Slug)
        }
    }

    /// The slug as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProviderSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Gateway providers in the order they should be tried.
///
/// An empty order is a real value and not the absence of one: a settings file
/// that writes `[]` clears a list a weaker file set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderOrder(Vec<ProviderSlug>);

impl ProviderOrder {
    /// An order that names nobody, leaving the choice to the gateway.
    #[must_use]
    pub const fn none() -> Self {
        Self(Vec::new())
    }

    /// The order these slugs spell.
    ///
    /// # Errors
    ///
    /// Refuses a slug that is not a provider identifier, a list longer than
    /// [`MAX_PROVIDER_ORDER_ENTRIES`], or a provider named twice.
    pub fn from_slugs<'a>(slugs: impl IntoIterator<Item = &'a str>) -> Result<Self, ProviderRoutingError> {
        let mut order = Vec::new();
        for raw in slugs {
            let slug = ProviderSlug::parse(raw)?;
            if order.len() >= MAX_PROVIDER_ORDER_ENTRIES {
                return Err(ProviderRoutingError::TooMany);
            }
            if order.contains(&slug) {
                return Err(ProviderRoutingError::Duplicate(slug.0));
            }
            order.push(slug);
        }
        Ok(Self(order))
    }

    /// The order a comma-separated list such as `"azure, anthropic"` spells,
    /// or `None` when it names nobody.
    ///
    /// # Errors
    ///
    /// The same as [`Self::from_slugs`].
    pub fn parse_list(raw: &str) -> Result<Option<Self>, ProviderRoutingError> {
        let order = Self::from_slugs(
            raw.split(',')
                .map(|token| token.trim_matches([' ', '\t', '\r', '\n']))
                .filter(|token| !token.is_empty()),
        )?;
        Ok((!order.is_empty()).then_some(order))
    }

    /// Whether the order names nobody.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The providers, first preference first.
    #[must_use]
    pub fn slugs(&self) -> &[ProviderSlug] {
        &self.0
    }
}

/// Which gateway providers a request may be served by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderRouting {
    order: ProviderOrder,
    strict: bool,
}

impl ProviderRouting {
    /// Routing that leaves every choice to the gateway.
    #[must_use]
    pub const fn gateway_default() -> Self {
        Self {
            order: ProviderOrder::none(),
            strict: false,
        }
    }

    /// Routing that tries `order` first, and only `order` when `strict`.
    #[must_use]
    pub const fn new(order: ProviderOrder, strict: bool) -> Self {
        Self { order, strict }
    }

    /// The providers to try, first preference first.
    #[must_use]
    pub const fn order(&self) -> &ProviderOrder {
        &self.order
    }

    /// Whether the order is a restriction rather than a preference.
    #[must_use]
    pub const fn strict(&self) -> bool {
        self.strict
    }

    /// Whether a request carrying this routing says anything about it.
    #[must_use]
    pub fn is_gateway_default(&self) -> bool {
        self.order.is_empty()
    }

    /// The routing a request on `provider` carries.
    ///
    /// Routing is a gateway control, so a turn on any other route carries none
    /// rather than being refused for a setting it cannot honour.
    #[must_use]
    pub fn for_provider(&self, provider: ProviderId) -> Self {
        if provider == ProviderId::Gateway {
            self.clone()
        } else {
            Self::gateway_default()
        }
    }
}

/// What one launch's flags say about routing, on top of what settings said.
///
/// Flags shape the launch they are given to and are never written back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderRoutingOverride {
    order: Option<ProviderOrder>,
    strict: Option<bool>,
}

impl ProviderRoutingOverride {
    /// Replaces any order an earlier flag gave.
    pub fn set_order(&mut self, order: ProviderOrder) {
        self.order = Some(order);
    }

    /// Records a strictness flag.
    ///
    /// # Errors
    ///
    /// [`ConflictingStrictnessError`] when an earlier flag said the opposite.
    pub fn set_strict(&mut self, strict: bool) -> Result<(), ConflictingStrictnessError> {
        if self.strict.is_some_and(|current| current != strict) {
            return Err(ConflictingStrictnessError);
        }
        self.strict = Some(strict);
        Ok(())
    }

    /// The order the flags gave, when they gave one.
    #[must_use]
    pub const fn order(&self) -> Option<&ProviderOrder> {
        self.order.as_ref()
    }

    /// The strictness the flags gave, when they gave one.
    #[must_use]
    pub const fn strict(&self) -> Option<bool> {
        self.strict
    }

    /// Whether the flags said anything about routing.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.order.is_none() && self.strict.is_none()
    }

    /// `base` with whatever the flags stated laid over it.
    #[must_use]
    pub fn applied_to(&self, base: &ProviderRouting) -> ProviderRouting {
        ProviderRouting::new(
            self.order.clone().unwrap_or_else(|| base.order().clone()),
            self.strict.unwrap_or(base.strict()),
        )
    }
}

/// A launch asked for strict and non-strict routing at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("--provider-strict and --no-provider-strict cannot be used together")]
pub struct ConflictingStrictnessError;

/// Why a served-provider name was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("a served provider is 1 to {MAX_SERVED_PROVIDER_BYTES} visible ASCII characters with no spaces")]
pub struct InvalidServedProviderError;

/// The gateway provider that actually served a completion.
///
/// The gateway reports it for display; a malformed report is dropped rather
/// than failing the turn, which is why the check is looser than a
/// [`ProviderSlug`] and only keeps the name printable and bounded.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ServedProvider(String);

impl ServedProvider {
    /// The served provider `raw` names.
    ///
    /// # Errors
    ///
    /// [`InvalidServedProviderError`] when `raw` is empty, longer than
    /// [`MAX_SERVED_PROVIDER_BYTES`], or holds anything but visible ASCII.
    pub fn parse(raw: &str) -> Result<Self, InvalidServedProviderError> {
        let valid = !raw.is_empty()
            && raw.len() <= MAX_SERVED_PROVIDER_BYTES
            && raw.bytes().all(|byte| (0x21..=0x7e).contains(&byte));
        if valid {
            Ok(Self(raw.to_owned()))
        } else {
            Err(InvalidServedProviderError)
        }
    }

    /// The name as reported.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ServedProvider {
    type Error = InvalidServedProviderError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<ServedProvider> for String {
    fn from(value: ServedProvider) -> Self {
        value.0
    }
}

impl fmt::Display for ServedProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests;
