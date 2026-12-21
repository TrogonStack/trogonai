//! What is worth saying about a command before it runs, and after it fails.

use std::path::Path;

use trogonai_harness_permissions::command_classification::{
    Token, analysis_command_tail, base_command_token, is_env_assignment, next_token, skip_whitespace,
    terminal_exit_segment, word_end,
};

/// A destructive effect visible at an executed command position.
///
/// Unknown wrappers and quoted or argument text remain unresolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestructiveEffect {
    /// The command can throw away work version control was holding.
    DiscardVersionControlState,
    /// The command can remove files.
    RemoveFiles,
}

/// Returns a destructive effect only when it appears at an executed command
/// position.
#[must_use]
pub fn destructive_effect_for(command: &str) -> Option<DestructiveEffect> {
    destructive_effect_in_analysis(analysis_command_tail(command))
}

/// A short note for command text with a high-risk shape.
#[must_use]
pub fn command_risk_note_for(command: &str) -> Option<&'static str> {
    destructive_effect_for(command).map(risk_note_for)
}

/// A narrower way to do the same thing, when the command text names one.
#[must_use]
pub fn command_safer_alternative_for(command: &str) -> Option<&'static str> {
    let analysis = analysis_command_tail(command);
    if let Some(risk) = destructive_effect_in_analysis(analysis) {
        return Some(safer_alternative_for_risk(risk));
    }

    if has_shell_boundary(command) {
        return None;
    }
    match base_command_token(analysis)? {
        "cat" | "less" | "more" => Some("safer: use read_file for file inspection"),
        "ls" => Some("safer: use glob_files for discovery"),
        "find" => Some("safer: use glob_files for discovery"),
        base if is_pattern_matcher(base) => Some("safer: use grep_files for exact local search"),
        _ => None,
    }
}

const fn risk_note_for(risk: DestructiveEffect) -> &'static str {
    match risk {
        DestructiveEffect::DiscardVersionControlState => "note: command may discard version-control state",
        DestructiveEffect::RemoveFiles => "note: command may remove files forcefully",
    }
}

const fn safer_alternative_for_risk(risk: DestructiveEffect) -> &'static str {
    match risk {
        DestructiveEffect::DiscardVersionControlState => {
            "safer: inspect git status first and revert only the intended files"
        }
        DestructiveEffect::RemoveFiles => "safer: inspect targets first",
    }
}

/// What a non-zero exit means, for the commands where it does not mean failure.
///
/// `grep` says "nothing matched" with a 1, and so do several others. Reporting
/// those as failures teaches a model to retry work that already answered.
#[must_use]
pub fn semantic_exit_annotation(command_text: &str, exit_code: i64, stderr_text: &str) -> Option<&'static str> {
    if exit_code == 0 {
        return None;
    }

    let terminal = terminal_exit_segment(analysis_command_tail(command_text))?;
    let base = base_command_token(terminal)?;

    match base {
        "find" => (exit_code == 1 && looks_like_find_access_issue(stderr_text))
            .then_some("note: some paths could not be read"),
        "diff" | "cmp" => (exit_code == 1).then_some("note: compared files differ"),
        "test" | "[" => (exit_code == 1).then_some("note: condition evaluated false"),
        base if is_pattern_matcher(base) => (exit_code == 1).then_some("note: no matches found"),
        _ => None,
    }
}

fn destructive_effect_in_analysis(command: &str) -> Option<DestructiveEffect> {
    let bytes = command.as_bytes();
    let mut effect: Option<DestructiveEffect> = None;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut in_comment = false;
    let mut word_active = false;
    let mut segment_start = 0;
    let mut index = 0;

    while index < bytes.len() {
        let ch = bytes[index];
        if in_comment {
            if ch != b'\n' {
                index += 1;
                continue;
            }
            in_comment = false;
            word_active = false;
            segment_start = index + 1;
            index += 1;
            continue;
        }
        if escaped {
            escaped = false;
            if ch != b'\n' {
                word_active = true;
            }
            index += 1;
            continue;
        }
        if ch == b'\\' && !in_single {
            escaped = true;
            index += 1;
            continue;
        }
        if ch == b'\'' && !in_double {
            in_single = !in_single;
            word_active = true;
            index += 1;
            continue;
        }
        if ch == b'"' && !in_single {
            in_double = !in_double;
            word_active = true;
            index += 1;
            continue;
        }
        if !in_single && (ch == b'$' || ch == b'`') {
            return None;
        }
        if in_single || in_double {
            index += 1;
            continue;
        }
        if ch == b'#' && !word_active {
            if effect.is_none() {
                effect = warning_at_command_position(&command[segment_start..index]);
            }
            in_comment = true;
            index += 1;
            continue;
        }
        if matches!(ch, b' ' | b'\t' | b'\r') {
            word_active = false;
            index += 1;
            continue;
        }
        if matches!(ch, b'<' | b'>' | b'(' | b')' | b'{' | b'}') {
            return None;
        }

        let boundary_start = index;
        let boundary_end = match ch {
            b';' | b'\n' => index + 1,
            b'&' => {
                if bytes.get(index + 1) == Some(&b'&') {
                    index += 1;
                }
                index + 1
            }
            b'|' => {
                if bytes.get(index + 1) == Some(&b'|') {
                    index += 1;
                }
                index + 1
            }
            _ => {
                word_active = true;
                index += 1;
                continue;
            }
        };
        if effect.is_none() {
            effect = warning_at_command_position(&command[segment_start..boundary_start]);
        }
        word_active = false;
        segment_start = boundary_end;
        index = boundary_end;
    }

    if in_single || in_double || escaped {
        return None;
    }
    if !in_comment && effect.is_none() {
        effect = warning_at_command_position(&command[segment_start..]);
    }
    effect
}

fn warning_at_command_position(command: &str) -> Option<DestructiveEffect> {
    let mut cursor = skip_whitespace(command, 0);
    while let Some(token) = next_token(command, cursor) {
        if !is_env_assignment(token.text) {
            break;
        }
        cursor = word_end(command, token.start)?;
    }
    let first = next_token(command, cursor)?;

    if let Some(tail) = privileged_command_tail(command, first)
        && let Some(risk) = warning_at_command_position(tail)
    {
        return Some(risk);
    }

    let rest = &command[first.end..];
    git_destructive_effect(first.text, rest).or_else(|| file_removal_effect(first.text, rest))
}

fn privileged_command_tail<'a>(command: &'a str, first: Token<'a>) -> Option<&'a str> {
    match first.text {
        "sudo" | "doas" => sudo_like_command_tail(command, first.end),
        "su" => su_command_tail(command, first.end),
        _ => None,
    }
}

fn sudo_like_command_tail(command: &str, start: usize) -> Option<&str> {
    let mut cursor = start;
    while let Some(token) = next_token(command, cursor) {
        if token.text == "--" {
            let next = next_token(command, token.end)?;
            return Some(&command[next.start..]);
        }
        if is_env_assignment(token.text) {
            cursor = word_end(command, token.start)?;
            continue;
        }
        if token.text.starts_with('-') {
            cursor = if privilege_option_takes_value(token.text) {
                next_token(command, token.end)?.end
            } else {
                token.end
            };
            continue;
        }
        return Some(&command[token.start..]);
    }
    None
}

fn privilege_option_takes_value(option: &str) -> bool {
    matches!(
        option,
        "-u" | "-g"
            | "-h"
            | "-p"
            | "-C"
            | "-T"
            | "-U"
            | "--user"
            | "--group"
            | "--host"
            | "--prompt"
            | "--close-from"
            | "--command-timeout"
            | "--other-user"
    )
}

fn su_command_tail(command: &str, start: usize) -> Option<&str> {
    let mut cursor = start;
    while let Some(token) = next_token(command, cursor) {
        if token.text == "-c" {
            return parse_su_command_argument(command, token.end);
        }
        cursor = token.end;
    }
    None
}

fn parse_su_command_argument(command: &str, start: usize) -> Option<&str> {
    let bytes = command.as_bytes();
    let cursor = skip_whitespace(command, start);
    if cursor >= bytes.len() {
        return None;
    }

    let quote = bytes[cursor];
    if quote == b'\'' || quote == b'"' {
        let payload_start = cursor + 1;
        let mut escaped = false;
        let mut index = payload_start;
        while index < bytes.len() {
            let ch = bytes[index];
            if escaped {
                escaped = false;
                index += 1;
                continue;
            }
            if quote == b'"' && ch == b'\\' {
                escaped = true;
                index += 1;
                continue;
            }
            if ch == quote {
                return Some(&command[payload_start..index]);
            }
            index += 1;
        }
        return None;
    }

    next_token(command, cursor).map(|token| token.text)
}

fn git_destructive_effect(command_name: &str, rest: &str) -> Option<DestructiveEffect> {
    if Path::new(command_name).file_name().and_then(|name| name.to_str()) != Some("git") {
        return None;
    }

    let sub = git_subcommand(rest)?;
    let args = git_effect_args(sub.text, &rest[sub.end..]);

    if !args.supported || args.help_or_version {
        return None;
    }
    if sub.text == "reset" && args.hard_reset {
        return Some(DestructiveEffect::DiscardVersionControlState);
    }
    if sub.text == "clean" && !args.dry_run {
        return Some(DestructiveEffect::RemoveFiles);
    }
    if sub.text == "rm" && !args.dry_run && args.has_operand {
        return Some(DestructiveEffect::RemoveFiles);
    }
    None
}

#[derive(Debug, Clone, Copy)]
struct GitEffectArgs {
    supported: bool,
    dry_run: bool,
    help_or_version: bool,
    hard_reset: bool,
    has_operand: bool,
}

impl Default for GitEffectArgs {
    fn default() -> Self {
        Self {
            supported: true,
            dry_run: false,
            help_or_version: false,
            hard_reset: false,
            has_operand: false,
        }
    }
}

fn git_effect_args(subcommand: &str, rest: &str) -> GitEffectArgs {
    let mut args = GitEffectArgs::default();
    let mut options = true;
    let mut offset = 0;

    while let Some(token) = next_token(rest, offset) {
        offset = token.end;
        if token_starts_shell_comment(token.text) {
            break;
        }
        if options && token.text == "--" {
            options = false;
            continue;
        }
        if !options {
            args.has_operand = true;
            continue;
        }
        if subcommand == "clean" {
            if let Some(exclude_index) = clean_exclude_short_index(token.text) {
                if token.text[1..exclude_index].contains(['n']) {
                    args.dry_run = true;
                }
                if token.text[1..exclude_index].contains(['h']) {
                    args.help_or_version = true;
                }
                if exclude_index + 1 == token.text.len() {
                    let Some(pattern) = next_token(rest, offset) else {
                        args.supported = false;
                        break;
                    };
                    if token_starts_shell_comment(pattern.text) {
                        args.supported = false;
                        break;
                    }
                    offset = pattern.end;
                }
                continue;
            }
            if token.text == "--exclude" {
                let Some(pattern) = next_token(rest, offset) else {
                    args.supported = false;
                    break;
                };
                if token_starts_shell_comment(pattern.text) {
                    args.supported = false;
                    break;
                }
                offset = pattern.end;
                continue;
            }
            if token.text.starts_with("--exclude=") && token.text.len() == "--exclude=".len() {
                args.supported = false;
                continue;
            }
        }
        if matches!(token.text, "--help" | "--version" | "-h") || short_option_contains(token.text, b'h') {
            args.help_or_version = true;
        }
        if token.text == "--hard" {
            args.hard_reset = true;
        }
        if matches!(token.text, "--dry-run" | "-n") || short_option_contains(token.text, b'n') {
            args.dry_run = true;
        }
        if token.text == "--pathspec-from-file" && subcommand != "clean" {
            let Some(path) = next_token(rest, offset) else {
                break;
            };
            if token_starts_shell_comment(path.text) {
                break;
            }
            args.has_operand = true;
            offset = path.end;
            continue;
        }
        if subcommand != "clean"
            && token.text.starts_with("--pathspec-from-file=")
            && token.text.len() > "--pathspec-from-file=".len()
        {
            args.has_operand = true;
            continue;
        }
        if !token.text.starts_with('-') {
            args.has_operand = true;
        }
    }
    args
}

fn clean_exclude_short_index(option: &str) -> Option<usize> {
    if option.len() < 2 || option.as_bytes()[0] != b'-' || option.as_bytes()[1] == b'-' {
        return None;
    }
    let relative = option[1..].find('e')?;
    Some(relative + 1)
}

fn short_option_contains(option: &str, needle: u8) -> bool {
    option.len() > 2
        && option.as_bytes()[0] == b'-'
        && option.as_bytes()[1] != b'-'
        && option[1..].contains(char::from(needle))
}

fn git_subcommand(rest: &str) -> Option<Token<'_>> {
    let mut offset = 0;
    while let Some(token) = next_token(rest, offset) {
        if token_starts_shell_comment(token.text) {
            return None;
        }
        if token.text == "--" {
            let subcommand = next_token(rest, token.end)?;
            return if token_starts_shell_comment(subcommand.text) {
                None
            } else {
                Some(subcommand)
            };
        }
        if !token.text.starts_with('-') {
            return Some(token);
        }
        if git_global_option_takes_value(token.text) {
            let value = next_token(rest, token.end)?;
            if token_starts_shell_comment(value.text) {
                return None;
            }
            offset = value.end;
            continue;
        }
        if git_global_option_has_inline_value(token.text) || git_global_flag(token.text) {
            offset = token.end;
            continue;
        }
        return None;
    }
    None
}

fn git_global_option_takes_value(option: &str) -> bool {
    matches!(
        option,
        "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
    )
}

fn git_global_option_has_inline_value(option: &str) -> bool {
    if option.starts_with("-C") && option.len() > 2 {
        return true;
    }
    if option.starts_with("-c") && option.len() > 2 {
        return true;
    }
    for prefix in ["--git-dir=", "--work-tree=", "--namespace=", "--config-env="] {
        if option.starts_with(prefix) && option.len() > prefix.len() {
            return true;
        }
    }
    false
}

fn git_global_flag(option: &str) -> bool {
    matches!(
        option,
        "--bare"
            | "--no-replace-objects"
            | "--literal-pathspecs"
            | "--glob-pathspecs"
            | "--noglob-pathspecs"
            | "--icase-pathspecs"
            | "--no-optional-locks"
            | "--no-pager"
            | "--paginate"
            | "-p"
            | "-P"
    )
}

fn file_removal_effect(command_name: &str, rest: &str) -> Option<DestructiveEffect> {
    let executable = Path::new(command_name).file_name().and_then(|name| name.to_str())?;
    if !matches!(executable, "rm" | "rmdir" | "unlink" | "shred") {
        return None;
    }
    removal_has_operand(executable, rest).then_some(DestructiveEffect::RemoveFiles)
}

fn removal_has_operand(executable: &str, rest: &str) -> bool {
    let mut offset = 0;
    while let Some(token) = next_token(rest, offset) {
        offset = token.end;
        if token_starts_shell_comment(token.text) {
            return false;
        }
        if matches!(token.text, "--help" | "--version") {
            return false;
        }
        if token.text == "--" {
            let Some(operand) = next_token(rest, offset) else {
                return false;
            };
            return !token_starts_shell_comment(operand.text);
        }
        if executable == "shred" && shred_option_takes_value(token.text) {
            let Some(value) = next_token(rest, offset) else {
                return false;
            };
            if token_starts_shell_comment(value.text) {
                return false;
            }
            offset = value.end;
            continue;
        }
        if token.text == "-" || !token.text.starts_with('-') {
            return true;
        }
    }
    false
}

fn shred_option_takes_value(option: &str) -> bool {
    matches!(option, "-n" | "-s" | "--iterations" | "--size" | "--random-source")
}

fn token_starts_shell_comment(token: &str) -> bool {
    token.as_bytes().first() == Some(&b'#')
}

fn is_pattern_matcher(command: &str) -> bool {
    matches!(command, "grep" | "egrep" | "fgrep" | "rg" | "ag")
}

fn looks_like_find_access_issue(stderr_text: &str) -> bool {
    contains_ascii_ignore_case(stderr_text, "permission denied")
        || contains_ascii_ignore_case(stderr_text, "operation not permitted")
}

fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

fn has_shell_boundary(command: &str) -> bool {
    command.contains([';', '&', '|', '<', '>', '$', '`', '\n'])
}

#[cfg(test)]
mod tests;
