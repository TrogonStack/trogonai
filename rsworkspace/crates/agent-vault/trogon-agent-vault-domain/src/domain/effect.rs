//! Claims on outward calls: who may make one, and the key the provider sees.
//!
//! A processor appends a claim event before it calls a provider, so only the
//! instance whose append wins makes the call. Every claim of one call carries
//! the same [`IdempotencyKey`], so a call repeated after a crash between the
//! claim and the result is deduplicated by the provider.

use std::fmt;

use buffa::EnumValue;
use trogonai_proto::agent_vault::types_v1alpha1 as types;

use super::ids::{AttemptId, ItemId};
use super::kinds::KindError;
use super::text::{TextFieldError, bounded_text};
use crate::constants::ID_MAX_LEN;

/// The processor instance that holds a claim.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DispatchId(String);

impl DispatchId {
    pub fn parse(raw: impl Into<String>) -> Result<Self, TextFieldError> {
        bounded_text("dispatch_id", raw, ID_MAX_LEN).map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for DispatchId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DispatchId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An outward call a processor makes for a payment card item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CardEffect {
    Tokenize,
    Verify,
    Forget,
    /// Tokenizes the capture of a card replacement.
    ReplaceTokenize,
    /// Asks the processor to approve the replacement token before it is used.
    ReplaceVerify,
    /// Forgets the token a card replacement displaced or the processor declined.
    ReplaceForget,
}

impl CardEffect {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tokenize => "tokenize",
            Self::Verify => "verify",
            Self::Forget => "forget",
            Self::ReplaceTokenize => "replace_tokenize",
            Self::ReplaceVerify => "replace_verify",
            Self::ReplaceForget => "replace_forget",
        }
    }

    pub const fn to_proto_enum(self) -> types::PaymentCardEffect {
        match self {
            Self::Tokenize => types::PaymentCardEffect::PAYMENT_CARD_EFFECT_TOKENIZE,
            Self::Verify => types::PaymentCardEffect::PAYMENT_CARD_EFFECT_VERIFY,
            Self::Forget => types::PaymentCardEffect::PAYMENT_CARD_EFFECT_FORGET,
            Self::ReplaceTokenize => types::PaymentCardEffect::PAYMENT_CARD_EFFECT_REPLACE_TOKENIZE,
            Self::ReplaceVerify => types::PaymentCardEffect::PAYMENT_CARD_EFFECT_REPLACE_VERIFY,
            Self::ReplaceForget => types::PaymentCardEffect::PAYMENT_CARD_EFFECT_REPLACE_FORGET,
        }
    }

    pub fn to_proto(self) -> EnumValue<types::PaymentCardEffect> {
        EnumValue::from(self.to_proto_enum())
    }
}

impl TryFrom<&EnumValue<types::PaymentCardEffect>> for CardEffect {
    type Error = KindError;

    fn try_from(value: &EnumValue<types::PaymentCardEffect>) -> Result<Self, Self::Error> {
        let unknown = KindError::UnknownCardEffect { value: value.to_i32() };
        Ok(match value.as_known().ok_or(unknown)? {
            types::PaymentCardEffect::PAYMENT_CARD_EFFECT_TOKENIZE => Self::Tokenize,
            types::PaymentCardEffect::PAYMENT_CARD_EFFECT_VERIFY => Self::Verify,
            types::PaymentCardEffect::PAYMENT_CARD_EFFECT_FORGET => Self::Forget,
            types::PaymentCardEffect::PAYMENT_CARD_EFFECT_REPLACE_TOKENIZE => Self::ReplaceTokenize,
            types::PaymentCardEffect::PAYMENT_CARD_EFFECT_REPLACE_VERIFY => Self::ReplaceVerify,
            types::PaymentCardEffect::PAYMENT_CARD_EFFECT_REPLACE_FORGET => Self::ReplaceForget,
            types::PaymentCardEffect::PAYMENT_CARD_EFFECT_UNSPECIFIED => return Err(unknown),
        })
    }
}

/// The key a provider deduplicates a repeated call by. It is derived from the
/// identity of the work, never from the claim, so a takeover repeats it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IdempotencyKey(String);

impl IdempotencyKey {
    /// The key of the call an attempt makes.
    pub fn for_attempt(attempt: &AttemptId) -> Self {
        Self(format!("agent-vault:attempt:{attempt}"))
    }

    /// The key of one outward call for a payment card.
    pub fn for_card_effect(item: &ItemId, effect: CardEffect) -> Self {
        Self(format!("agent-vault:item:{item}:{}", effect.as_str()))
    }

    /// The key of one outward call of the `replacement`-th replacement of a
    /// payment card. A retry of the same replacement repeats it; the next
    /// replacement gets its own.
    pub fn for_card_replacement(item: &ItemId, effect: CardEffect, replacement: u32) -> Self {
        Self(format!(
            "agent-vault:item:{item}:replacement:{replacement}:{}",
            effect.as_str()
        ))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for IdempotencyKey {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for IdempotencyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
