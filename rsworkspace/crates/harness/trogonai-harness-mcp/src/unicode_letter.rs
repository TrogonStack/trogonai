//! The Unicode Letter property, as a table.

mod constants;
use constants::RANGES;

/// Reports whether `codepoint` carries the Unicode Letter property.
#[must_use]
pub fn contains(codepoint: u32) -> bool {
    RANGES
        .binary_search_by(|(first, last)| {
            if codepoint < *first {
                std::cmp::Ordering::Greater
            } else if codepoint > *last {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

#[cfg(test)]
mod tests;
