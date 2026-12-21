//! JSON numbers kept exactly as they were written.
//!
//! Every number is normalized on the way in, so two numbers are numerically
//! equal exactly when they are structurally equal: leading and trailing zeros
//! are gone, and zero has one spelling with no sign.

use std::cmp::Ordering;

use serde_json::Value;
use thiserror::Error;

/// The ceilings that stop a hostile lexeme from costing unbounded work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The longest lexeme that will be looked at.
    pub max_lexeme_bytes: usize,
    /// The largest power of ten a normalized number may carry.
    pub max_exponent_abs: i64,
    /// The most digits a divisibility check may expand to.
    pub max_expanded_digits: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_lexeme_bytes: 4096,
            max_exponent_abs: 1_000_000,
            max_expanded_digits: 8192,
        }
    }
}

/// Why a lexeme did not become a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum NumberError {
    /// The text is not a JSON number.
    #[error("the text is not a JSON number")]
    Invalid,
    /// The number is well formed but past one of the limits.
    #[error("the JSON number is past a parsing limit")]
    LimitExceeded,
}

/// One JSON number, normalized and exact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Number {
    negative: bool,
    digits: Vec<u8>,
    exponent: i64,
}

impl Number {
    /// Reads one JSON number lexeme.
    ///
    /// # Errors
    ///
    /// Returns [`NumberError::Invalid`] when `lexeme` is not a JSON number,
    /// and [`NumberError::LimitExceeded`] when it is one but is too long or
    /// carries too large a power of ten.
    pub fn parse(lexeme: &str, limits: &Limits) -> Result<Self, NumberError> {
        let bytes = lexeme.as_bytes();
        if bytes.is_empty() {
            return Err(NumberError::Invalid);
        }
        if bytes.len() > limits.max_lexeme_bytes {
            return Err(NumberError::LimitExceeded);
        }

        let mut index = 0;
        let negative = bytes[index] == b'-';
        if negative {
            index += 1;
            if index == bytes.len() {
                return Err(NumberError::Invalid);
            }
        }

        let mut raw_digits: Vec<u8> = Vec::new();
        let mut fraction_digits = 0usize;
        if bytes[index] == b'0' {
            raw_digits.push(b'0');
            index += 1;
            if index < bytes.len() && bytes[index].is_ascii_digit() {
                return Err(NumberError::Invalid);
            }
        } else if bytes[index].is_ascii_digit() {
            while index < bytes.len() && bytes[index].is_ascii_digit() {
                raw_digits.push(bytes[index]);
                index += 1;
            }
        } else {
            return Err(NumberError::Invalid);
        }

        if index < bytes.len() && bytes[index] == b'.' {
            index += 1;
            let fraction_start = index;
            while index < bytes.len() && bytes[index].is_ascii_digit() {
                raw_digits.push(bytes[index]);
                index += 1;
            }
            if index == fraction_start {
                return Err(NumberError::Invalid);
            }
            fraction_digits = index - fraction_start;
        }

        let mut explicit_exponent = 0i64;
        if index < bytes.len() && (bytes[index] == b'e' || bytes[index] == b'E') {
            index += 1;
            if index == bytes.len() {
                return Err(NumberError::Invalid);
            }
            let mut exponent_negative = false;
            if bytes[index] == b'+' || bytes[index] == b'-' {
                exponent_negative = bytes[index] == b'-';
                index += 1;
            }
            let exponent_start = index;
            while index < bytes.len() && bytes[index].is_ascii_digit() {
                let digit = i64::from(bytes[index] - b'0');
                explicit_exponent = explicit_exponent
                    .checked_mul(10)
                    .and_then(|scaled| scaled.checked_add(digit))
                    .ok_or(NumberError::LimitExceeded)?;
                if explicit_exponent > limits.max_exponent_abs {
                    return Err(NumberError::LimitExceeded);
                }
                index += 1;
            }
            if index == exponent_start {
                return Err(NumberError::Invalid);
            }
            if exponent_negative {
                explicit_exponent = -explicit_exponent;
            }
        }
        if index != bytes.len() {
            return Err(NumberError::Invalid);
        }
        if raw_digits.len() > limits.max_lexeme_bytes {
            return Err(NumberError::LimitExceeded);
        }

        let first_nonzero = raw_digits
            .iter()
            .position(|digit| *digit != b'0')
            .unwrap_or(raw_digits.len());
        if first_nonzero == raw_digits.len() {
            return Ok(Self {
                negative: false,
                digits: vec![b'0'],
                exponent: 0,
            });
        }

        let mut significant_end = raw_digits.len();
        while raw_digits[significant_end - 1] == b'0' {
            significant_end -= 1;
        }
        let removed_trailing = raw_digits.len() - significant_end;
        let fractional_exponent = i64::try_from(fraction_digits).map_err(|_| NumberError::LimitExceeded)?;
        let trailing_exponent = i64::try_from(removed_trailing).map_err(|_| NumberError::LimitExceeded)?;
        let exponent = explicit_exponent
            .checked_sub(fractional_exponent)
            .and_then(|shifted| shifted.checked_add(trailing_exponent))
            .ok_or(NumberError::LimitExceeded)?;
        if exponent > limits.max_exponent_abs || exponent < -limits.max_exponent_abs {
            return Err(NumberError::LimitExceeded);
        }
        Ok(Self {
            negative,
            digits: raw_digits[first_nonzero..significant_end].to_vec(),
            exponent,
        })
    }

    /// Reports whether the number is zero.
    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.digits == *b"0"
    }

    /// Reports whether the number is a whole number.
    #[must_use]
    pub fn is_integer(&self) -> bool {
        self.is_zero() || self.exponent >= 0
    }

    /// Reports whether the number is below zero.
    #[must_use]
    pub const fn is_negative(&self) -> bool {
        self.negative
    }

    /// The significant digits, most significant first, as ASCII.
    #[must_use]
    pub fn digits(&self) -> &[u8] {
        &self.digits
    }

    /// The power of ten the significant digits are scaled by.
    #[must_use]
    pub const fn exponent(&self) -> i64 {
        self.exponent
    }

    /// Returns the number as a `usize`, when it is a whole number that fits.
    #[must_use]
    pub fn to_non_negative_usize(&self) -> Option<usize> {
        if self.negative || !self.is_integer() {
            return None;
        }
        let mut result = 0usize;
        for digit in &self.digits {
            result = result.checked_mul(10)?;
            result = result.checked_add(usize::from(digit - b'0'))?;
        }
        let zero_count = usize::try_from(self.exponent).ok()?;
        for _ in 0..zero_count {
            result = result.checked_mul(10)?;
        }
        Some(result)
    }

    /// Reports whether `self` divides evenly by `divisor`.
    ///
    /// # Errors
    ///
    /// Returns [`NumberError::Invalid`] when `divisor` is zero, and
    /// [`NumberError::LimitExceeded`] when lining the two up would take more
    /// digits than [`Limits::max_expanded_digits`] allows.
    pub fn is_multiple_of(&self, divisor: &Self, limits: &Limits) -> Result<bool, NumberError> {
        if divisor.is_zero() {
            return Err(NumberError::Invalid);
        }
        if self.is_zero() {
            return Ok(true);
        }
        let delta = self
            .exponent
            .checked_sub(divisor.exponent)
            .ok_or(NumberError::LimitExceeded)?;
        let numerator_zeros = if delta > 0 {
            usize::try_from(delta).map_err(|_| NumberError::LimitExceeded)?
        } else {
            0
        };
        let denominator_zeros = if delta < 0 {
            usize::try_from(delta.checked_neg().ok_or(NumberError::LimitExceeded)?)
                .map_err(|_| NumberError::LimitExceeded)?
        } else {
            0
        };
        let numerator_len = self
            .digits
            .len()
            .checked_add(numerator_zeros)
            .ok_or(NumberError::LimitExceeded)?;
        let denominator_len = divisor
            .digits
            .len()
            .checked_add(denominator_zeros)
            .ok_or(NumberError::LimitExceeded)?;
        if numerator_len > limits.max_expanded_digits || denominator_len > limits.max_expanded_digits {
            return Err(NumberError::LimitExceeded);
        }

        let numerator = expanded_digits(&self.digits, numerator_zeros);
        let denominator = expanded_digits(&divisor.digits, denominator_zeros);
        Ok(divides_evenly(&numerator, &denominator))
    }
}

impl PartialOrd for Number {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Number {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.is_zero(), other.is_zero()) {
            (true, true) => return Ordering::Equal,
            (true, false) => {
                return if other.negative {
                    Ordering::Greater
                } else {
                    Ordering::Less
                };
            }
            (false, true) => {
                return if self.negative {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
            (false, false) => {}
        }
        if self.negative != other.negative {
            return if self.negative {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let magnitude = magnitude_order(self, other);
        if self.negative { magnitude.reverse() } else { magnitude }
    }
}

/// Reads a number out of a parsed JSON value.
///
/// A value that is not a number is not an error: the caller asked whether
/// there was a number there, and the answer is no.
///
/// When `serde_json` is built with `arbitrary_precision`, a parsed number still
/// carries the digits it was written with, so no JSON number is rounded through
/// a `f64` on its way here. That is what lets `const`, `enum`, `multipleOf` and
/// the bounds compare numbers a `f64` cannot tell apart. Without it the value
/// text is the integer, or the shortest text that reads back as the same `f64`,
/// and what the value already lost stays lost; the text is read through
/// `Number::to_string` either way, so the same code serves both builds.
///
/// # Errors
///
/// Whatever [`Number::parse`] reports for the value's lexeme.
pub fn from_value(value: &Value, limits: &Limits) -> Result<Option<Number>, NumberError> {
    let Value::Number(number) = value else {
        return Ok(None);
    };
    Number::parse(&number.to_string(), limits).map(Some)
}

/// Where the leading digit sits. A lexeme is bounded by `max_lexeme_bytes`,
/// so its digit count always fits an `i64`; saturating keeps that true
/// without a panic path.
fn places(number: &Number) -> i64 {
    i64::try_from(number.digits.len())
        .unwrap_or(i64::MAX)
        .saturating_add(number.exponent)
}

fn magnitude_order(left: &Number, right: &Number) -> Ordering {
    let left_places = places(left);
    let right_places = places(right);
    match left_places.cmp(&right_places) {
        Ordering::Equal => {}
        other => return other,
    }
    let max_digits = left.digits.len().max(right.digits.len());
    for index in 0..max_digits {
        let left_digit = left.digits.get(index).copied().unwrap_or(b'0');
        let right_digit = right.digits.get(index).copied().unwrap_or(b'0');
        match left_digit.cmp(&right_digit) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    Ordering::Equal
}

fn expanded_digits(digits: &[u8], zero_count: usize) -> Vec<u8> {
    let mut output = Vec::with_capacity(digits.len() + zero_count);
    output.extend(digits.iter().map(|byte| byte - b'0'));
    output.resize(digits.len() + zero_count, 0);
    output
}

/// Schoolbook long division over decimal digit values, kept for the remainder.
fn divides_evenly(numerator: &[u8], denominator: &[u8]) -> bool {
    let mut remainder: Vec<u8> = Vec::with_capacity(denominator.len() + 1);
    for digit in numerator {
        if !remainder.is_empty() || *digit != 0 {
            remainder.push(*digit);
        }
        while !is_shorter_value(&remainder, denominator) {
            subtract_in_place(&mut remainder, denominator);
        }
    }
    remainder.is_empty()
}

fn is_shorter_value(left: &[u8], right: &[u8]) -> bool {
    match left.len().cmp(&right.len()) {
        Ordering::Equal => left < right,
        other => other == Ordering::Less,
    }
}

fn subtract_in_place(left: &mut Vec<u8>, right: &[u8]) {
    let offset = left.len() - right.len();
    let mut borrow = false;
    for index in (0..left.len()).rev() {
        let subtrahend = if index >= offset { right[index - offset] } else { 0 };
        let taken = subtrahend + u8::from(borrow);
        if left[index] >= taken {
            left[index] -= taken;
            borrow = false;
        } else {
            left[index] = left[index] + 10 - taken;
            borrow = true;
        }
    }
    let lead = left.iter().position(|digit| *digit != 0).unwrap_or(left.len());
    left.drain(..lead);
}

/// Whether this build of `serde_json` keeps a number's written digits, which
/// decides whether a test may ask for precision a `f64` cannot hold.
#[cfg(test)]
pub(crate) fn preserves_lexemes() -> bool {
    let probe = "0.10000000000000000000001";
    serde_json::from_str::<Value>(probe).is_ok_and(|value| format!("{value}") == probe)
}

#[cfg(test)]
mod tests;
