//! Putting a JSON document back on one line.

use std::fmt::Write as _;

mod constants;
use constants::WRITE_CANNOT_FAIL;

/// Appends `json` to `out` without insignificant whitespace and with raw
/// control bytes inside string literals escaped.
pub fn write_compact(out: &mut String, json: &str) {
    let mut in_string = false;
    let mut escape_pending = false;
    for character in json.chars() {
        if !in_string {
            match character {
                ' ' | '\t' | '\n' | '\r' => {}
                _ => {
                    if character == '"' {
                        in_string = true;
                    }
                    out.push(character);
                }
            }
            continue;
        }
        if (character as u32) < 0x20 {
            write!(out, "\\u{:04x}", character as u32).expect(WRITE_CANNOT_FAIL);
            escape_pending = false;
            continue;
        }
        out.push(character);
        if escape_pending {
            escape_pending = false;
        } else {
            match character {
                '\\' => escape_pending = true,
                '"' => in_string = false,
                _ => {}
            }
        }
    }
}

/// Returns `json` compacted, for callers with nowhere else to put it.
pub fn compact(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    write_compact(&mut out, json);
    out
}

#[cfg(test)]
mod tests;
