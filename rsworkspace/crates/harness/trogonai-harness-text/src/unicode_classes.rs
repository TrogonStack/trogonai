//! Unicode 17.0 emphasis flanking classes.

use crate::unicode_classes_data::{PUNCTUATION_RANGES, Range, SPACE_RANGES};

/// CommonMark punctuation: any code point in general category P* or S*.
#[must_use]
pub fn is_punctuation_or_symbol(cp: u32) -> bool {
    if cp < 0x80 {
        return cp > 0x20 && cp < 0x7f && !((cp as u8).is_ascii_alphanumeric());
    }
    contains_codepoint(&PUNCTUATION_RANGES, cp)
}

/// CommonMark whitespace: general category Zs plus tab, line feed, form feed,
/// and carriage return.
#[must_use]
pub fn is_whitespace(cp: u32) -> bool {
    if cp < 0x80 {
        return matches!(cp, 0x20 | 0x09 | 0x0a | 0x0c | 0x0d);
    }
    contains_codepoint(&SPACE_RANGES, cp)
}

fn contains_codepoint(ranges: &[Range], cp: u32) -> bool {
    let mut lo = 0;
    let mut hi = ranges.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let range = ranges[mid];
        if cp < range.first {
            hi = mid;
        } else if cp > range.last {
            lo = mid + 1;
        } else {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flanking_classes_follow_unicode_general_categories() {
        assert!(is_punctuation_or_symbol(0x2014));
        assert!(is_punctuation_or_symbol(0x201C));
        assert!(is_punctuation_or_symbol(0x00D7));
        assert!(is_punctuation_or_symbol(0xFF0C));
        assert!(is_punctuation_or_symbol(0x1F600));
        assert!(is_punctuation_or_symbol(0x1F979));
        assert!(!is_punctuation_or_symbol(0x00B5));
        assert!(!is_punctuation_or_symbol(0x00AA));
        assert!(!is_punctuation_or_symbol(0x3031));
        assert!(!is_punctuation_or_symbol(0x4E2D));
        assert!(!is_punctuation_or_symbol(0x2460));
        assert!(is_punctuation_or_symbol(b'*' as u32) && !is_punctuation_or_symbol(b'a' as u32));
        assert!(is_whitespace(0x00A0) && is_whitespace(0x3000) && is_whitespace(0x2003));
        assert!(is_whitespace(b' ' as u32) && is_whitespace(b'\t' as u32));
        assert!(!is_whitespace(0x200B));
    }
}
