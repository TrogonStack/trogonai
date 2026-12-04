//! Programs that only transform what reaches them: `sort`, `uniq` and `cut`,
//! and the two that do nothing at all, `true` and `false`.
//!
//! Like `cat`, `wc` and `grep` here, the filters take no operand. A file they
//! were given would be read around the file tools' own checks, and two of them
//! write through an operand or an option: `uniq in out` writes `out`, and
//! `sort -o` its file. They read the pipeline's input and nothing else, and
//! every option is named rather than refused, so one that writes (`sort -o`),
//! spills to a chosen directory (`sort -T`) or runs a program (GNU's
//! `--compress-program`) needs approval.

use super::{ApprovalReason, DirectStage, EnvironmentProfile, StageAdmission};

/// `true` or `false`, which take no arguments here.
pub(super) fn plan_constant(words: &[&str], executable: &'static str) -> StageAdmission {
    if words.len() != 1 {
        return refused();
    }
    direct(executable, vec![executable.to_owned()])
}

/// `sort` on its input, by the reviewed keys and orders.
pub(super) fn plan_sort(words: &[&str]) -> StageAdmission {
    const SORT: &str = "/usr/bin/sort";
    let mut argv = vec![SORT.to_owned()];
    let mut options = Options::new(&words[1..]);
    while let Some(option) = options.next() {
        match option {
            Opt::Flag(flag @ ('n' | 'r' | 'u' | 'f' | 'b' | 'd' | 'h')) => {
                argv.push(format!("-{flag}"));
            }
            Opt::Flag(key @ ('k' | 't')) => {
                let Some(value) = options.value() else {
                    return refused();
                };
                let valid = if key == 'k' {
                    sort_key(value)
                } else {
                    single_character(value)
                };
                if !valid {
                    return refused();
                }
                argv.push(format!("-{key}"));
                argv.push(value.to_owned());
            }
            _ => return refused(),
        }
    }
    direct(SORT, argv)
}

/// `uniq` on its input, counting or keeping repeats.
pub(super) fn plan_uniq(words: &[&str]) -> StageAdmission {
    const UNIQ: &str = "/usr/bin/uniq";
    let mut argv = vec![UNIQ.to_owned()];
    let mut options = Options::new(&words[1..]);
    while let Some(option) = options.next() {
        match option {
            Opt::Flag(flag @ ('c' | 'd' | 'u' | 'i')) => argv.push(format!("-{flag}")),
            _ => return refused(),
        }
    }
    direct(UNIQ, argv)
}

/// `cut` on its input, selecting bytes, characters or fields.
pub(super) fn plan_cut(words: &[&str]) -> StageAdmission {
    const CUT: &str = "/usr/bin/cut";
    let mut argv = vec![CUT.to_owned()];
    let mut selects = false;
    let mut options = Options::new(&words[1..]);
    while let Some(option) = options.next() {
        match option {
            Opt::Flag('s') => argv.push("-s".to_owned()),
            Opt::Flag(flag @ ('b' | 'c' | 'f' | 'd')) => {
                let Some(value) = options.value() else {
                    return refused();
                };
                let valid = if flag == 'd' {
                    single_character(value)
                } else {
                    selects = true;
                    cut_list(value)
                };
                if !valid {
                    return refused();
                }
                argv.push(format!("-{flag}"));
                argv.push(value.to_owned());
            }
            _ => return refused(),
        }
    }
    if !selects {
        return refused();
    }
    direct(CUT, argv)
}

fn direct(executable: &'static str, argv: Vec<String>) -> StageAdmission {
    StageAdmission::Direct(DirectStage {
        executable,
        argv,
        environment_profile: EnvironmentProfile::BasicReadOnly,
    })
}

const fn refused() -> StageAdmission {
    StageAdmission::ApprovalRequired(ApprovalReason::UnsupportedArgument)
}

/// A `sort -k` key: field and character positions with their orders.
fn sort_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value.starts_with(|c: char| c.is_ascii_digit())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b',' | b'.' | b'n' | b'r' | b'b' | b'f'))
}

/// A `cut` list: positions and ranges.
fn cut_list(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.bytes().any(|byte| byte.is_ascii_digit())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b',' | b'-'))
}

/// A delimiter: exactly one character.
fn single_character(value: &str) -> bool {
    value.chars().count() == 1
}

/// One option a filter was given.
enum Opt {
    /// A single-letter option.
    Flag(char),
    /// Anything else: an operand, a long option, `-` or `--`.
    Other,
}

/// Reads short options the way `getopt` does: letters may be grouped, and an
/// option that takes a value reads the rest of its word or the next word.
struct Options<'w> {
    words: &'w [&'w str],
    /// The word being read and how far into it.
    current: Option<(&'w str, usize)>,
}

impl<'w> Options<'w> {
    const fn new(words: &'w [&'w str]) -> Self {
        Self { words, current: None }
    }

    fn next(&mut self) -> Option<Opt> {
        if let Some((word, at)) = self.current {
            if let Some(flag) = word[at..].chars().next() {
                self.current = Some((word, at + flag.len_utf8()));
                return Some(Opt::Flag(flag));
            }
            self.current = None;
        }
        let (&word, rest) = self.words.split_first()?;
        self.words = rest;
        if word.len() < 2 || !word.starts_with('-') || word.starts_with("--") {
            return Some(Opt::Other);
        }
        self.current = Some((word, 1));
        self.next()
    }

    /// The value of the option just read: the rest of its word, or the next.
    fn value(&mut self) -> Option<&'w str> {
        if let Some((word, at)) = self.current.take()
            && at < word.len()
        {
            return Some(&word[at..]);
        }
        let (&word, rest) = self.words.split_first()?;
        self.words = rest;
        Some(word)
    }
}
