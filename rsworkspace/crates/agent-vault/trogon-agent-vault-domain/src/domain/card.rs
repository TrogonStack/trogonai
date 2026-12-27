//! Card and money value objects.

use std::num::NonZeroU64;

use trogonai_proto::agent_vault::types_v1alpha1 as types;

use crate::constants::{CARD_EXPIRY_MAX_YEAR, CARD_EXPIRY_MIN_YEAR};

/// Why a card expiry was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CardExpiryError {
    #[error("expiry month {month} is not 1 to 12")]
    Month { month: u32 },
    #[error("expiry year {year} is not {CARD_EXPIRY_MIN_YEAR} to {CARD_EXPIRY_MAX_YEAR}")]
    Year { year: u32 },
}

/// The month and year a card expires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CardExpiry {
    month: u32,
    year: u32,
}

impl CardExpiry {
    pub fn new(month: u32, year: u32) -> Result<Self, CardExpiryError> {
        if !(1..=12).contains(&month) {
            return Err(CardExpiryError::Month { month });
        }
        if !(CARD_EXPIRY_MIN_YEAR..=CARD_EXPIRY_MAX_YEAR).contains(&year) {
            return Err(CardExpiryError::Year { year });
        }
        Ok(Self { month, year })
    }

    pub const fn month(self) -> u32 {
        self.month
    }

    pub const fn year(self) -> u32 {
        self.year
    }

    pub fn to_proto(self) -> types::CardExpiry {
        types::CardExpiry {
            month: self.month,
            year: self.year,
        }
    }
}

impl TryFrom<&types::CardExpiry> for CardExpiry {
    type Error = CardExpiryError;

    fn try_from(value: &types::CardExpiry) -> Result<Self, Self::Error> {
        Self::new(value.month, value.year)
    }
}

/// Why a currency or an amount was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MoneyError {
    #[error("currency '{raw}' is not three upper-case letters")]
    Currency { raw: String },
    #[error("amount must be greater than zero")]
    ZeroAmount,
}

/// An ISO 4217 style currency code: three upper-case ASCII letters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Currency(String);

impl Currency {
    pub fn parse(raw: impl Into<String>) -> Result<Self, MoneyError> {
        let raw = raw.into();
        if raw.len() != 3 || !raw.chars().all(|c| c.is_ascii_uppercase()) {
            return Err(MoneyError::Currency { raw });
        }
        Ok(Self(raw))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A charged amount in the currency's minor unit.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Money {
    amount_minor: NonZeroU64,
    currency: Currency,
}

impl Money {
    pub fn new(amount_minor: u64, currency: Currency) -> Result<Self, MoneyError> {
        let amount_minor = NonZeroU64::new(amount_minor).ok_or(MoneyError::ZeroAmount)?;
        Ok(Self { amount_minor, currency })
    }

    pub const fn amount_minor(&self) -> u64 {
        self.amount_minor.get()
    }

    pub fn currency(&self) -> &Currency {
        &self.currency
    }

    pub fn to_proto(&self) -> types::Money {
        types::Money {
            amount_minor: self.amount_minor.get(),
            currency: self.currency.0.clone(),
        }
    }
}

impl TryFrom<&types::Money> for Money {
    type Error = MoneyError;

    fn try_from(value: &types::Money) -> Result<Self, Self::Error> {
        Self::new(value.amount_minor, Currency::parse(value.currency.clone())?)
    }
}
