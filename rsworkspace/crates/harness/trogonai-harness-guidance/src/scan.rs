//! What one markdown document refers to.
//!
//! The scan is line-based, like the reader that loads these files: there is no
//! markdown parser between the file and the model, so there is none here
//! either. Fenced blocks and HTML comments are tracked so that an example of a
//! broken link inside a fence is not itself reported as one.

use std::path::{Path, PathBuf};

use trogonai_harness_skills::DEFAULT_SKILL_RESOURCE;

use crate::constants::NEGATIONS;
use crate::facts::PackageManager;

/// Which convention a guidance file follows, which decides who reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DocumentKind {
    /// `AGENTS.md`: loaded into every turn whose target sits under it.
    Instructions,
    /// `CLAUDE.md`: read by other harnesses, never by this one.
    ForeignInstructions,
    /// A skill's `SKILL.md`: loaded when the skill is.
    Skill,
    /// Any other markdown named on the command line. Only what it refers to
    /// is checked; nothing loads it, so it has no size or precedence.
    Other,
}

impl DocumentKind {
    /// What a guidance file is, from its file name: [`DocumentKind::Other`]
    /// for a name no harness gives a guidance file.
    #[must_use]
    pub fn from_file_name(name: &str) -> Self {
        match name {
            "AGENTS.md" => Self::Instructions,
            "CLAUDE.md" => Self::ForeignInstructions,
            DEFAULT_SKILL_RESOURCE => Self::Skill,
            _ => Self::Other,
        }
    }

    /// The stable name used in JSON output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Instructions => "instructions",
            Self::ForeignInstructions => "foreign_instructions",
            Self::Skill => "skill",
            Self::Other => "other",
        }
    }
}

/// One guidance file and what it says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// Where the file is, relative to the workspace root.
    pub path: PathBuf,
    /// Which convention it follows.
    pub kind: DocumentKind,
    /// The file's text.
    pub text: String,
    /// Bytes on disk, which can exceed `text` when the file was not UTF-8 clean.
    pub bytes: usize,
    /// What the text refers to, scanned once here so the gatherer and the
    /// checks read the same list.
    pub references: Vec<Reference>,
}

impl Document {
    /// A document from text already read.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>, kind: DocumentKind, text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            path: path.into(),
            kind,
            bytes: text.len(),
            references: references(&text),
            text,
        }
    }

    /// A document from the bytes on disk. Invalid UTF-8 is replaced rather
    /// than refused, because the model is shown the same replacement.
    #[must_use]
    pub fn from_bytes(path: impl Into<PathBuf>, kind: DocumentKind, bytes: Vec<u8>) -> Self {
        let len = bytes.len();
        let text = String::from_utf8(bytes).unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned());
        Self {
            bytes: len,
            ..Self::new(path, kind, text)
        }
    }

    /// The directory the document's relative references start from.
    #[must_use]
    pub fn directory(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new(""))
    }
}

/// Where in a document something was said. Both are 1-based; the column counts
/// characters, not bytes, so an editor lands on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    /// The line.
    pub line: usize,
    /// The column.
    pub column: usize,
}

/// Which task runner an invocation names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Runner {
    /// `pnpm run`, `npm run`, `yarn run` or `bun run`: a `package.json` script.
    Package(PackageManager),
    /// `mise run`: a mise task.
    Mise,
}

/// Whether a sentence asks for a package manager or forbids it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stance {
    /// "Use pnpm."
    Prescribed,
    /// "Never use npm."
    Forbidden,
}

/// One thing a document refers to that the workspace can confirm or refute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reference {
    /// A markdown link to a local file: `[text](docs/guide.md)`.
    Link {
        /// Where it was written.
        at: Position,
        /// The target as written, fragment removed.
        target: String,
    },
    /// A path written in a code span: `` `crates/core/agent` ``.
    PathMention {
        /// Where it was written.
        at: Position,
        /// The path as written, with a leading `./` and trailing `/` removed.
        path: String,
    },
    /// A task-runner invocation: `mise run components`.
    Task {
        /// Where it was written.
        at: Position,
        /// Which runner.
        runner: Runner,
        /// The task or script name.
        name: String,
    },
    /// A cargo package selector: `cargo test -p trogonai-harness-agent`.
    CargoPackage {
        /// Where it was written.
        at: Position,
        /// The package name.
        name: String,
    },
    /// A sentence that asks for or forbids a package manager.
    PackageManagerClaim {
        /// Where it was written.
        at: Position,
        /// Which manager.
        manager: PackageManager,
        /// Asked for or forbidden.
        stance: Stance,
    },
}

/// What kind of line the scanner is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineState {
    Prose,
    /// Inside a fence opened by `count` copies of `marker`.
    Fence {
        marker: char,
        count: usize,
        shell: bool,
    },
    Comment,
}

/// Every reference a document makes, in document order.
#[must_use]
pub fn references(text: &str) -> Vec<Reference> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = Vec::new();
    let mut state = LineState::Prose;
    for (index, raw) in text.lines().enumerate() {
        let line_no = index + 1;
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        match state {
            LineState::Comment => {
                if line.contains("-->") {
                    state = LineState::Prose;
                }
            }
            LineState::Fence { marker, count, shell } => {
                if closes_fence(line, marker, count) {
                    state = LineState::Prose;
                } else if shell {
                    command_references(line, line_no, 1, &mut out);
                }
            }
            LineState::Prose => {
                if let Some((marker, count, info)) = opens_fence(line) {
                    state = LineState::Fence {
                        marker,
                        count,
                        shell: is_shell_info(info),
                    };
                    continue;
                }
                let trimmed = line.trim_start();
                if trimmed.starts_with("<!--") {
                    if !trimmed.contains("-->") {
                        state = LineState::Comment;
                    }
                    continue;
                }
                prose_references(line, line_no, &mut out);
            }
        }
    }
    out
}

/// `(marker, count, info)` when the line opens a fence.
fn opens_fence(line: &str) -> Option<(char, usize, &str)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let marker = rest.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let count = rest.chars().take_while(|c| *c == marker).count();
    if count < 3 {
        return None;
    }
    let info = rest[count..].trim();
    if marker == '`' && info.contains('`') {
        return None;
    }
    Some((marker, count, info))
}

fn closes_fence(line: &str, marker: char, count: usize) -> bool {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let run = trimmed.chars().take_while(|c| *c == marker).count();
    run >= count && trimmed[run..].trim().is_empty()
}

/// Whether a fence's commands are meant to be run. An unlabelled fence counts:
/// most "run this" blocks in an `AGENTS.md` carry no language.
fn is_shell_info(info: &str) -> bool {
    let lang = info.split_whitespace().next().unwrap_or("");
    matches!(
        lang,
        "" | "sh" | "bash" | "zsh" | "fish" | "shell" | "console" | "shell-session" | "text"
    )
}

/// Links, code spans and claims on one prose line.
fn prose_references(line: &str, line_no: usize, out: &mut Vec<Reference>) {
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut code_spans: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let (byte, c) = chars[i];
        if c == '`' {
            let run = chars[i..].iter().take_while(|(_, c)| *c == '`').count();
            if let Some(close) = find_closing_run(&chars, i + run, run) {
                let start = chars[i + run].0;
                let end = chars[close].0;
                let content = line[start..end].trim();
                let column = i + run + 1;
                code_span_references(content, line_no, column, out);
                code_spans.push((byte, chars.get(close + run).map_or(line.len(), |(b, _)| *b)));
                i = close + run;
                continue;
            }
            i += run;
            continue;
        }
        i += 1;
    }
    link_references(line, line_no, &code_spans, out);
    claim_references(line, line_no, out);
}

fn find_closing_run(chars: &[(usize, char)], from: usize, run: usize) -> Option<usize> {
    let mut j = from;
    while j < chars.len() {
        if chars[j].1 == '`' {
            let len = chars[j..].iter().take_while(|(_, c)| *c == '`').count();
            if len == run {
                return Some(j);
            }
            j += len;
        } else {
            j += 1;
        }
    }
    None
}

fn inside(spans: &[(usize, usize)], byte: usize) -> bool {
    spans.iter().any(|(start, end)| byte >= *start && byte < *end)
}

fn char_column(line: &str, byte: usize) -> usize {
    line[..byte].chars().count() + 1
}

/// `[text](target)` and `[label]: target` links to local files.
fn link_references(line: &str, line_no: usize, code: &[(usize, usize)], out: &mut Vec<Reference>) {
    let trimmed = line.trim_start();
    if trimmed.starts_with('[')
        && let Some(close) = trimmed.find("]:")
    {
        let offset = line.len() - trimmed.len();
        let target_part = trimmed[close + 2..].trim_start();
        let target = target_part.split_whitespace().next().unwrap_or("");
        let byte = offset + close + 2 + (trimmed[close + 2..].len() - target_part.len());
        push_link(target, line_no, char_column(line, byte), out);
        return;
    }
    let mut search = 0;
    while let Some(found) = line[search..].find("](") {
        let open = search + found + 2;
        search = open;
        if inside(code, open) {
            continue;
        }
        let Some(close) = line[open..].find(')') else {
            break;
        };
        let inner = line[open..open + close].trim();
        let inner = inner
            .strip_prefix('<')
            .and_then(|s| s.strip_suffix('>'))
            .unwrap_or(inner);
        let target = inner.split_whitespace().next().unwrap_or("");
        push_link(target, line_no, char_column(line, open), out);
        search = open + close;
    }
}

fn push_link(target: &str, line_no: usize, column: usize, out: &mut Vec<Reference>) {
    if target.is_empty() || target.starts_with('#') || has_scheme(target) {
        return;
    }
    let target = target.split(['#', '?']).next().unwrap_or("");
    if target.is_empty() {
        return;
    }
    out.push(Reference::Link {
        at: Position { line: line_no, column },
        target: target.replace("%20", " "),
    });
}

/// `https:`, `mailto:` and the like. A Windows drive letter is not a scheme
/// anyone writes in a guidance file, so one letter before a colon still counts.
fn has_scheme(target: &str) -> bool {
    let Some(colon) = target.find(':') else {
        return false;
    };
    let scheme = &target[..colon];
    !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// A code span is either a command or a path; it is checked as both, and each
/// check is narrow enough that a span which is neither yields nothing.
fn code_span_references(content: &str, line_no: usize, column: usize, out: &mut Vec<Reference>) {
    command_references(content, line_no, column, out);
    if let Some(path) = path_like(content) {
        out.push(Reference::PathMention {
            at: Position { line: line_no, column },
            path,
        });
    }
}

/// The workspace path a code span names, if it reads as one.
///
/// Only spans with a `/` count. A bare `Cargo.toml` is as often a kind of file
/// as a particular one, and reporting every generic mention would bury the
/// stale ones.
fn path_like(content: &str) -> Option<String> {
    let mut text = content;
    if text.is_empty()
        || text.chars().any(char::is_whitespace)
        || text.contains("://")
        || text.contains("::")
        || text.starts_with(['-', '~', '/', '$', '@'])
    {
        return None;
    }
    // `src/lib.rs:42` and `src/lib.rs:42:7` name a file.
    while let Some((head, tail)) = text.rsplit_once(':') {
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            text = head;
        } else {
            break;
        }
    }
    if text.chars().any(|c| {
        matches!(
            c,
            '*' | '?'
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | '|'
                | '='
                | ','
                | ';'
                | ':'
                | '('
                | ')'
                | '\''
                | '"'
                | '`'
                | '\\'
                | '%'
                | '&'
                | '!'
                | '#'
        )
    }) {
        return None;
    }
    let text = text.strip_prefix("./").unwrap_or(text);
    let text = text.trim_end_matches('/');
    if !text.contains('/') || text.split('/').any(|s| s.is_empty() || is_placeholder(s)) {
        return None;
    }
    Some(text.to_owned())
}

/// `NN-topic.ts`, `XXX`, `...`: a segment that stands for a name rather than
/// being one.
fn is_placeholder(segment: &str) -> bool {
    if segment.contains("...") {
        return true;
    }
    let head: String = segment.chars().take_while(|c| !matches!(c, '-' | '_' | '.')).collect();
    let mut chars = head.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    head.len() >= 2 && matches!(first, 'N' | 'X' | 'Y') && chars.all(|c| c == first)
}

/// Task invocations and cargo package selectors in one command line.
fn command_references(line: &str, line_no: usize, column: usize, out: &mut Vec<Reference>) {
    let line = line.trim_start();
    let line = line.strip_prefix("$ ").unwrap_or(line);
    let words: Vec<&str> = line.split_whitespace().collect();
    let at = Position { line: line_no, column };
    let mut segment_start = true;
    let mut i = 0;
    while i < words.len() {
        let word = words[i];
        if matches!(word, "&&" | "||" | ";" | "|") {
            segment_start = true;
            i += 1;
            continue;
        }
        if !segment_start {
            i += 1;
            continue;
        }
        // Leading `VAR=value` assignments do not change which program runs.
        if word.contains('=') && !word.starts_with('-') {
            i += 1;
            continue;
        }
        segment_start = false;
        let program = word.rsplit('/').next().unwrap_or(word);
        let rest = &words[i + 1..];
        match (program, PackageManager::from_program(program)) {
            (_, Some(manager)) => {
                if let [sub, name, ..] = rest
                    && matches!(*sub, "run" | "run-script")
                    && let Some(name) = task_name(name)
                    && !runs_a_file(&name)
                {
                    out.push(Reference::Task {
                        at,
                        runner: Runner::Package(manager),
                        name,
                    });
                }
            }
            ("mise", None) => {
                if let [sub, name, ..] = rest
                    && matches!(*sub, "run" | "r")
                    && let Some(name) = task_name(name)
                {
                    out.push(Reference::Task {
                        at,
                        runner: Runner::Mise,
                        name,
                    });
                }
            }
            ("cargo", None) => cargo_packages(rest, at, out),
            _ => {}
        }
        i += 1;
    }
}

/// `bun run src/index.ts` runs a file, not a script.
fn runs_a_file(name: &str) -> bool {
    name.contains('/')
        || [".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts"]
            .iter()
            .any(|ext| name.ends_with(ext))
}

/// A task name as written, or nothing when the word is a flag or a placeholder.
fn task_name(word: &str) -> Option<String> {
    let word = word.trim_end_matches([';', ',', '.', ')']);
    if word.is_empty()
        || word.starts_with(['-', '<', '$', '{', '[', '"', '\''])
        || word.contains(['*', '`'])
        || matches!(word, "&&" | "||" | "|")
    {
        return None;
    }
    Some(word.to_owned())
}

fn cargo_packages(rest: &[&str], at: Position, out: &mut Vec<Reference>) {
    let mut j = 0;
    while j < rest.len() {
        let word = rest[j];
        if matches!(word, "&&" | "||" | ";" | "|") {
            return;
        }
        let name = if word == "-p" || word == "--package" {
            j += 1;
            rest.get(j).copied()
        } else {
            word.strip_prefix("--package=")
        };
        if let Some(name) = name.and_then(task_name)
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            out.push(Reference::CargoPackage { at, name });
        }
        j += 1;
    }
}

/// "Use pnpm", "pnpm only", "never use npm": which manager a prose line asks
/// for or forbids. Words inside code spans count, since that is how most
/// guidance names them; only the words in the same clause decide the stance,
/// so "don't use npm; use pnpm" asks for pnpm.
fn claim_references(line: &str, line_no: usize, out: &mut Vec<Reference>) {
    let lower = line.to_ascii_lowercase();
    let words = clause_words(&lower);
    let mut seen: Vec<PackageManager> = Vec::new();
    let mut last_stance: Option<Stance> = None;
    for (index, word) in words.iter().enumerate() {
        // `Bun.sleep` and `BUN_INSTALL` name the runtime or a variable, not
        // the package manager; the manager is written in lower case.
        let original = &line[word.byte..word.byte + word.text.len()];
        let Some(manager) = PackageManager::from_program(&word.text).filter(|_| original == word.text) else {
            continue;
        };
        let before: Vec<&str> = words[..index]
            .iter()
            .filter(|w| w.clause == word.clause)
            .map(|w| w.text.as_str())
            .collect();
        let after = words
            .get(index + 1)
            .filter(|w| w.clause == word.clause)
            .map(|w| w.text.as_str());
        let negated = negated_by(&before);
        let asks = before.iter().any(|w| matches!(*w, "use" | "using" | "always")) || after == Some("only");
        // "Never use npm, npx or yarn": a clause that is only a list of
        // managers shares the stance of the clause before it.
        let only_a_list = before
            .iter()
            .all(|w| PackageManager::from_program(w).is_some() || matches!(*w, "npx" | "or" | "nor" | "and"));
        let stance = if negated {
            Stance::Forbidden
        } else if asks {
            Stance::Prescribed
        } else if only_a_list && let Some(stance) = last_stance {
            stance
        } else {
            continue;
        };
        last_stance = Some(stance);
        if seen.contains(&manager) {
            continue;
        }
        seen.push(manager);
        out.push(Reference::PackageManagerClaim {
            at: Position {
                line: line_no,
                column: char_column(line, word.byte),
            },
            manager,
            stance,
        });
    }
}

/// Whether the words before a manager, in its clause, forbid it.
///
/// "Instead" and "rather" turn the sentence: "instead of npm" and "rather
/// than npm" forbid what follows, while a bare "instead" ("don't use npm,
/// instead use pnpm") ends the negation before it, so the manager after it
/// is asked for.
fn negated_by(before: &[&str]) -> bool {
    let mut negated = false;
    for (index, word) in before.iter().enumerate() {
        let next = before.get(index + 1).copied();
        match (*word, next) {
            ("instead", Some("of")) | ("rather", Some("than")) => negated = true,
            ("instead" | "rather", _) => negated = false,
            (word, _) if NEGATIONS.contains(&word) => negated = true,
            _ => {}
        }
    }
    negated
}

/// One lower-case word, where it starts, and which clause of the line it is in.
struct ClauseWord {
    byte: usize,
    text: String,
    clause: usize,
}

/// Words split at clause punctuation. Apostrophes and hyphens stay inside a
/// word, so "don't" is one word and `pnpm-lock` is not `pnpm`.
fn clause_words(lower: &str) -> Vec<ClauseWord> {
    let mut words = Vec::new();
    let mut start: Option<usize> = None;
    let mut clause = 0;
    let flush = |start: &mut Option<usize>, end: usize, clause: usize, words: &mut Vec<ClauseWord>| {
        if let Some(s) = start.take() {
            words.push(ClauseWord {
                byte: s,
                text: lower[s..end].trim_matches(['\'', '-']).to_owned(),
                clause,
            });
        }
    };
    let mut chars = lower.char_indices().peekable();
    while let Some((byte, c)) = chars.next() {
        let inner_dot =
            c == '.' && start.is_some() && chars.peek().is_some_and(|(_, next)| next.is_ascii_alphanumeric());
        if c.is_ascii_alphanumeric() || matches!(c, '\'' | '-' | '_') || inner_dot {
            start.get_or_insert(byte);
            continue;
        }
        flush(&mut start, byte, clause, &mut words);
        if matches!(c, '.' | ';' | '!' | '?' | ',' | ':' | '(' | ')') {
            clause += 1;
        }
    }
    flush(&mut start, lower.len(), clause, &mut words);
    words
}

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests;
