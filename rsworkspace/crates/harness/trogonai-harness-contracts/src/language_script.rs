//! Which writing system a run of text belongs to.

/// A writing system the runtime counts in a message.
///
/// Hiragana and katakana collapse into [`Self::Japanese`] when a profile is summarized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Script {
    /// The Latin alphabet, including its accented letters.
    Latin,
    /// The Cyrillic alphabet.
    Cyrillic,
    /// The Arabic abjad, including its presentation forms.
    Arabic,
    /// The Hebrew abjad.
    Hebrew,
    /// The Devanagari abugida.
    Devanagari,
    /// The Thai abugida.
    Thai,
    /// The Greek alphabet.
    Greek,
    /// Hangul, which is written for Korean and nothing else.
    Hangul,
    /// Japanese kana plus any han characters beside them.
    Japanese,
    /// Han characters, which several languages share.
    Han,
}

/// How much of a message belongs to one script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    /// The script that won, when one did.
    pub script: Option<Script>,
    /// Every counted letter in the message.
    pub letters: usize,
    /// How many letters belong to the winning script.
    pub dominant_letters: usize,
}

/// Both prose views the response-language gate reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProsePair {
    /// Every letter, including Latin identifiers.
    pub all: Profile,
    /// The same text with Latin stripped before counting.
    pub non_latin: Profile,
}

/// The script profile of every letter in `text`.
#[must_use]
pub fn profile(text: &str) -> Profile {
    profile_bytes(text.as_bytes())
}

/// The script profile of every counted byte in `text`.
#[must_use]
pub fn profile_bytes(text: &[u8]) -> Profile {
    profile_with_filter(text, false, true)
}

/// The script profile of the prose in `text`.
#[must_use]
pub fn profile_prose(text: &str) -> Profile {
    profile_prose_bytes(text.as_bytes())
}

/// The script profile of the prose bytes in `text`.
#[must_use]
pub fn profile_prose_bytes(text: &[u8]) -> Profile {
    profile_with_filter(text, true, true)
}

/// The script profile of the non-Latin prose in `text`.
#[must_use]
pub fn profile_non_latin_prose(text: &str) -> Profile {
    profile_non_latin_prose_bytes(text.as_bytes())
}

/// The script profile of the non-Latin prose bytes in `text`.
#[must_use]
pub fn profile_non_latin_prose_bytes(text: &[u8]) -> Profile {
    profile_with_filter(text, true, false)
}

/// The all-Latin and non-Latin prose profiles of `text`.
#[must_use]
pub fn profile_prose_pair(text: &str) -> ProsePair {
    profile_prose_pair_bytes(text.as_bytes())
}

/// The all-Latin and non-Latin prose profiles of `text`.
#[must_use]
pub fn profile_prose_pair_bytes(text: &[u8]) -> ProsePair {
    let mut counts = count_text(text, true);
    let all = summarize(counts);
    counts.latin = 0;
    ProsePair {
        all,
        non_latin: summarize(counts),
    }
}

#[derive(Default, Clone, Copy)]
struct Counts {
    latin: usize,
    cyrillic: usize,
    arabic: usize,
    hebrew: usize,
    devanagari: usize,
    thai: usize,
    greek: usize,
    hangul: usize,
    hiragana: usize,
    katakana: usize,
    han: usize,
}

impl Counts {
    fn total(self) -> usize {
        self.latin
            + self.cyrillic
            + self.arabic
            + self.hebrew
            + self.devanagari
            + self.thai
            + self.greek
            + self.hangul
            + self.hiragana
            + self.katakana
            + self.han
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Quote {
    None,
    Double,
    CurlySingle,
    CurlyDouble,
}

fn profile_with_filter(text: &[u8], prose_only: bool, include_latin: bool) -> Profile {
    let mut counts = count_text(text, prose_only);
    if !include_latin {
        counts.latin = 0;
    }
    summarize(counts)
}

fn count_text(text: &[u8], prose_only: bool) -> Counts {
    let mut counts = Counts::default();
    let mut index = 0;
    let mut in_code = false;
    let mut quote = Quote::None;
    let mut delimiter_depth: usize = 0;

    while index < text.len() {
        let width = match utf8_sequence_length(text[index]) {
            Some(width) => width,
            None => {
                index += 1;
                continue;
            }
        };
        if index + width > text.len() {
            break;
        }
        let codepoint = match decode_utf8(&text[index..index + width]) {
            Some(codepoint) => codepoint,
            None => {
                index += width;
                continue;
            }
        };

        if prose_only {
            if codepoint == u32::from(b'`') {
                let mut run_end = index + width;
                while run_end < text.len() && text[run_end] == b'`' {
                    run_end += 1;
                }
                in_code = !in_code;
                index = run_end;
                continue;
            }
            if in_code {
                index += width;
                continue;
            }
            if quote != Quote::None {
                let closes_quote = match quote {
                    Quote::None => false,
                    Quote::Double => codepoint == u32::from(b'"'),
                    Quote::CurlySingle => codepoint == 0x2019,
                    Quote::CurlyDouble => codepoint == 0x201D,
                };
                if closes_quote {
                    quote = Quote::None;
                }
                index += width;
                continue;
            }
            if delimiter_depth > 0 {
                if is_open_delimiter(codepoint) {
                    delimiter_depth = delimiter_depth.saturating_add(1);
                } else if is_close_delimiter(codepoint) {
                    delimiter_depth -= 1;
                }
                index += width;
                continue;
            }
            quote = match codepoint {
                0x22 => Quote::Double,
                0x2018 => Quote::CurlySingle,
                0x201C => Quote::CurlyDouble,
                _ => Quote::None,
            };
            if quote != Quote::None {
                index += width;
                continue;
            }
            if is_open_delimiter(codepoint) {
                delimiter_depth = 1;
                index += width;
                continue;
            }
        }

        classify_codepoint(&mut counts, codepoint);
        index += width;
    }

    counts
}

fn summarize(counts: Counts) -> Profile {
    let letters = counts.total();
    if counts.hiragana + counts.katakana > 0 {
        return Profile {
            script: Some(Script::Japanese),
            letters,
            dominant_letters: counts.hiragana + counts.katakana + counts.han,
        };
    }
    if counts.hangul > 0 {
        return Profile {
            script: Some(Script::Hangul),
            letters,
            dominant_letters: counts.hangul,
        };
    }

    let candidates = [
        (Script::Han, counts.han),
        (Script::Arabic, counts.arabic),
        (Script::Hebrew, counts.hebrew),
        (Script::Cyrillic, counts.cyrillic),
        (Script::Greek, counts.greek),
        (Script::Devanagari, counts.devanagari),
        (Script::Thai, counts.thai),
        (Script::Latin, counts.latin),
    ];

    let mut best_script = None;
    let mut best_count = 0;
    let mut tied = false;
    for (script, count) in candidates {
        if count == 0 {
            continue;
        }
        if count > best_count {
            best_script = Some(script);
            best_count = count;
            tied = false;
        } else if count == best_count {
            tied = true;
        }
    }

    Profile {
        script: if tied { None } else { best_script },
        letters,
        dominant_letters: best_count,
    }
}

fn is_open_delimiter(codepoint: u32) -> bool {
    matches!(codepoint, 0x28 | 0x5B | 0x7B | 0xFF08 | 0x3010 | 0x300C)
}

fn is_close_delimiter(codepoint: u32) -> bool {
    matches!(codepoint, 0x29 | 0x5D | 0x7D | 0xFF09 | 0x3011 | 0x300D)
}

fn classify_codepoint(counts: &mut Counts, codepoint: u32) {
    if is_latin_codepoint(codepoint) {
        counts.latin += 1;
    } else if is_cyrillic_codepoint(codepoint) {
        counts.cyrillic += 1;
    } else if is_arabic_codepoint(codepoint) {
        counts.arabic += 1;
    } else if is_hebrew_codepoint(codepoint) {
        counts.hebrew += 1;
    } else if is_devanagari_codepoint(codepoint) {
        counts.devanagari += 1;
    } else if is_thai_codepoint(codepoint) {
        counts.thai += 1;
    } else if is_greek_codepoint(codepoint) {
        counts.greek += 1;
    } else if is_hangul_codepoint(codepoint) {
        counts.hangul += 1;
    } else if (0x3040..=0x309F).contains(&codepoint) {
        counts.hiragana += 1;
    } else if (0x30A0..=0x30FF).contains(&codepoint)
        || (0x31F0..=0x31FF).contains(&codepoint)
        || (0xFF66..=0xFF9F).contains(&codepoint)
    {
        counts.katakana += 1;
    } else if is_han_codepoint(codepoint) {
        counts.han += 1;
    }
}

fn is_latin_codepoint(codepoint: u32) -> bool {
    matches!(codepoint, 0x41..=0x5A | 0x61..=0x7A | 0x00C0..=0x024F | 0x1E00..=0x1EFF)
}

fn is_cyrillic_codepoint(codepoint: u32) -> bool {
    matches!(codepoint, 0x0400..=0x052F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F)
}

fn is_arabic_codepoint(codepoint: u32) -> bool {
    matches!(
        codepoint,
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF
    )
}

fn is_hebrew_codepoint(codepoint: u32) -> bool {
    (0x0590..=0x05FF).contains(&codepoint)
}

fn is_devanagari_codepoint(codepoint: u32) -> bool {
    matches!(codepoint, 0x0900..=0x097F | 0xA8E0..=0xA8FF)
}

fn is_thai_codepoint(codepoint: u32) -> bool {
    (0x0E00..=0x0E7F).contains(&codepoint)
}

fn is_greek_codepoint(codepoint: u32) -> bool {
    matches!(codepoint, 0x0370..=0x03FF | 0x1F00..=0x1FFF)
}

fn is_hangul_codepoint(codepoint: u32) -> bool {
    matches!(
        codepoint,
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7AF | 0xD7B0..=0xD7FF
    )
}

fn is_han_codepoint(codepoint: u32) -> bool {
    matches!(
        codepoint,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
            | 0x2B740..=0x2B81F
            | 0x2B820..=0x2CEAF
    )
}

fn utf8_sequence_length(first: u8) -> Option<usize> {
    if first < 0x80 {
        Some(1)
    } else if (first & 0xE0) == 0xC0 {
        Some(2)
    } else if (first & 0xF0) == 0xE0 {
        Some(3)
    } else if (first & 0xF8) == 0xF0 {
        Some(4)
    } else {
        None
    }
}

fn decode_utf8(bytes: &[u8]) -> Option<u32> {
    let width = utf8_sequence_length(bytes[0])?;
    if bytes.len() < width {
        return None;
    }
    let codepoint = match width {
        1 => u32::from(bytes[0]),
        2 => {
            if (bytes[1] & 0xC0) != 0x80 {
                return None;
            }
            u32::from(bytes[0] & 0x1F) << 6 | u32::from(bytes[1] & 0x3F)
        }
        3 => {
            if bytes[1..width].iter().any(|byte| (*byte & 0xC0) != 0x80) {
                return None;
            }
            u32::from(bytes[0] & 0x0F) << 12 | u32::from(bytes[1] & 0x3F) << 6 | u32::from(bytes[2] & 0x3F)
        }
        4 => {
            if bytes[1..width].iter().any(|byte| (*byte & 0xC0) != 0x80) {
                return None;
            }
            u32::from(bytes[0] & 0x07) << 18
                | u32::from(bytes[1] & 0x3F) << 12
                | u32::from(bytes[2] & 0x3F) << 6
                | u32::from(bytes[3] & 0x3F)
        }
        _ => return None,
    };
    if codepoint > 0x10_FFFF || (0xD800..=0xDFFF).contains(&codepoint) {
        return None;
    }
    Some(codepoint)
}

#[cfg(test)]
mod tests;
