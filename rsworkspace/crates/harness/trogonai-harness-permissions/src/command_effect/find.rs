//! `find`, limited to tests that only read what a directory listing reads.
//!
//! It prints names, like `ls`, so it takes the same view of paths: any
//! starting point, since a name is all it shows. What makes `find` more than
//! a listing is its actions, and every one that runs a program (`-exec`,
//! `-ok` and their `dir` forms), deletes (`-delete`) or writes a file
//! (`-fprint`, `-fls` and the rest) is left out by naming what is allowed
//! instead of what is not. The options before the starting points (`-L`,
//! `-E`, `-D` and the rest) are left out with them.
//!
//! Both finds read a word beginning with `-`, `!` or `(` as the start of the
//! expression, even after `--`, so that is where the starting points end
//! here too: a path is never spelled that way, and nothing after it is read
//! as a path.

use super::{ApprovalReason, DirectStage, EnvironmentProfile, StageAdmission, bounded_decimal};

mod constants;
use constants::{FIND, MAX_DEPTH, MAX_STARTING_POINTS};

/// Plans `find` over its starting points with a reviewed expression.
pub(super) fn plan_find(words: &[&str]) -> StageAdmission {
    let refused = StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument);
    let mut index = 1;
    let mut starting_points = Vec::new();
    while index < words.len() && !begins_expression(words[index]) {
        starting_points.push(words[index]);
        index += 1;
    }
    if starting_points.len() > MAX_STARTING_POINTS {
        return refused;
    }
    let mut argv = vec![FIND.to_owned()];
    // BSD find needs a starting point and GNU find assumes `.`; naming it
    // makes them run the same search.
    if starting_points.is_empty() {
        argv.push(".".to_owned());
    }
    argv.extend(starting_points.iter().map(|point| (*point).to_owned()));
    while index < words.len() {
        let word = words[index];
        let takes: Option<fn(&str) -> bool> = match word {
            "-print" | "-print0" | "-ls" | "-empty" | "-prune" | "-depth" | "-true" | "-false" | "-not" | "!"
            | "-o" | "-or" | "-a" | "-and" | "(" | ")" => None,
            "-name" | "-iname" | "-path" | "-ipath" | "-newer" => Some(any_value),
            "-type" => Some(file_type),
            "-maxdepth" | "-mindepth" => Some(depth),
            "-size" => Some(size),
            "-mtime" | "-mmin" => Some(signed_count),
            _ => return refused,
        };
        argv.push(word.to_owned());
        index += 1;
        if let Some(valid) = takes {
            let Some(value) = words.get(index) else {
                return refused;
            };
            if !valid(value) {
                return refused;
            }
            argv.push((*value).to_owned());
            index += 1;
        }
    }
    StageAdmission::Direct(DirectStage {
        executable: FIND,
        argv,
        environment_profile: EnvironmentProfile::BasicReadOnly,
    })
}

fn begins_expression(word: &str) -> bool {
    word.starts_with('-') || word == "!" || word == "(" || word == ")"
}

fn any_value(value: &str) -> bool {
    !value.is_empty()
}

/// The file types both finds know.
fn file_type(value: &str) -> bool {
    matches!(value, "f" | "d" | "l" | "p" | "s" | "b" | "c")
}

fn depth(value: &str) -> bool {
    bounded_decimal(value, MAX_DEPTH)
}

/// `[+-]N` with one of the units both finds read the same way, or none.
fn size(value: &str) -> bool {
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    let digits = digits.strip_suffix(['c', 'k', 'M', 'G']).unwrap_or(digits);
    (1..=12).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// `[+-]N` days or minutes.
fn signed_count(value: &str) -> bool {
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    (1..=9).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
}
