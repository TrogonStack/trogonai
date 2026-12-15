//! Facts admission can prove about a call before asking a reviewer.

use trogonai_harness_permissions::classification::{Action, CommandAction, ProvenBindings};
use trogonai_harness_permissions::command_lex;

use std::path::{Component, Path, PathBuf};

use trogonai_harness_workspace::repository_git_programs;

use crate::command_admission::CommandContext;
use crate::current_branch;

mod constants;
use constants::{
    COMMAND_PREFIXES, DIRECTORY_CHANGES, GIT_LOCATION_SETTINGS, GIT_OPTIONS_WITH_VALUE, MAX_NESTED_SCRIPTS,
    SCOPE_BRACKETS, SCOPE_ENDS, SCRIPT_SHELLS, SHELL_KEYWORDS, SHELL_WORD_BREAKS,
};

/// What a review may treat as already settled about the call.
///
/// # Errors
///
/// Returns [`std::io::Error`] only when branch lookup fails with out-of-memory;
/// here branch lookup is infallible aside from absence.
pub async fn proven_bindings_for_action(
    action: &Action<'_>,
    files: &dyn trogonai_harness_host::FileSystem,
) -> ProvenBindings {
    let Action::Command(command) = action else {
        return ProvenBindings::default();
    };
    let cwd = Path::new(command.resolved_cwd);
    let mut bindings = ProvenBindings::default();
    let targets = git_targets(command.command, cwd);
    let label = targets.dirs.len() > 1;
    for dir in &targets.dirs {
        // Git looks for its repository from the directory it is really in,
        // so a link on the way there leads it to the repository the link
        // points into, not the one around the link. A directory that cannot
        // be resolved is scanned as written, but that is only a guess.
        let dir = &match files.canonicalize(dir).await {
            Ok(real) => real,
            Err(_) => {
                bindings.repository_git_programs_incomplete = true;
                dir.clone()
            }
        };
        let found = repository_git_programs(files, dir).await;
        bindings.repository_git_programs_incomplete |= !found.complete;
        bindings
            .repository_git_programs
            .extend(found.entries.into_iter().map(|entry| match label {
                true => format!("{}: {entry}", dir.display()),
                false => entry,
            }));
    }
    bindings.repository_git_programs_incomplete |= !targets.certain;
    if let Some(expected) = direct_git_push_branch(command.command)
        && let Some(branch) = current_branch::read_current_branch(files, cwd).await
        && expected == branch
    {
        bindings.current_branch = Some(branch);
    }
    bindings
}

/// Whether git, run by this command, would also start programs the
/// repository names, or might: its config or hooks name one, or what they
/// name could not all be read.
///
/// An answer a person gave earlier cannot stand in for one about such a
/// command. The hooks are listed by name, so a hook script rewritten since
/// then looks the same as the one they were shown.
pub async fn command_runs_repository_programs(
    context: &CommandContext,
    files: &dyn trogonai_harness_host::FileSystem,
) -> bool {
    let action = Action::Command(CommandAction {
        command: &context.command,
        resolved_cwd: &context.resolved_cwd,
        background: context.background,
        target_os: context.target_os,
    });
    let bindings = proven_bindings_for_action(&action, files).await;
    bindings.repository_git_programs_incomplete || !bindings.repository_git_programs.is_empty()
}

/// The directories a command would run git in, as far as its text tells.
#[derive(Debug, PartialEq, Eq)]
struct GitTargets {
    /// Each directory git would start in, in the order the command names them.
    dirs: Vec<PathBuf>,
    /// False when git may run somewhere these do not cover: a directory that
    /// is only known once the shell expands it, a variable or option that
    /// points git at another repository, or nesting too deep to follow.
    certain: bool,
    /// Whether a directory change moved the shell somewhere this could not
    /// follow. It matters only to a git run after it, so it counts against
    /// `certain` only once git is found.
    moved_unsure: bool,
}

/// Where the command would run git.
///
/// `cd` moves the directory for the words after it, `git -C` for that one
/// git, and a script handed to a shell as one quoted word is read the same
/// way. Following them matters because the repository whose config runs is
/// the one git starts in, not the one the command was typed in. Anything
/// this cannot follow makes the answer uncertain rather than wrong.
fn git_targets(command: &str, cwd: &Path) -> GitTargets {
    let mut targets = GitTargets {
        dirs: Vec::new(),
        certain: true,
        moved_unsure: false,
    };
    collect_git_targets(command, cwd, MAX_NESTED_SCRIPTS, &mut targets);
    targets.certain &= !(targets.moved_unsure && !targets.dirs.is_empty());
    targets
}

fn collect_git_targets(command: &str, cwd: &Path, depth: usize, targets: &mut GitTargets) {
    let Ok(argv) = command_lex::tokenize_argv(command) else {
        if mentions_git(command) {
            targets.add(cwd);
            targets.certain = false;
        }
        return;
    };
    let mut dir = cwd.to_path_buf();
    let one_chain = command_is_one_and_chain(command, &argv);
    let mut names = CommandNames::new(command);
    let mut index = 0;
    while index < argv.len() {
        if names.is_unknown(&argv, index) {
            targets.certain = false;
        }
        if let Some((script, next)) = handed_script(command, &argv, index) {
            match (script, depth) {
                (Some(script), 1..) => collect_git_targets(&script, &dir, depth - 1, targets),
                _ => targets.certain = false,
            }
            index = next;
            continue;
        }
        let value = argv[index].value.as_str();
        if GIT_LOCATION_SETTINGS.iter().any(|name| value.starts_with(name)) {
            targets.certain = false;
        }
        if !argv[index].quoted && DIRECTORY_CHANGES.contains(&value) {
            match argv.get(index + 1) {
                Some(next)
                    if !is_operator(next)
                        && literal_shell_token(next.raw)
                        && !next.value.starts_with('-')
                        && command_lex::redirection_kind(&next.value).is_none() =>
                {
                    dir = directory_after(&dir, &next.value, targets);
                    // The new directory holds for the git after it only when
                    // the change is a link of one `&&` chain: then git runs
                    // after it, in the same shell, and only if it worked.
                    let opens_chain = index == 0 || argv.get(index - 1).is_some_and(is_and);
                    let closes_link = argv.get(index + 2).is_none_or(is_and);
                    targets.moved_unsure |= !(one_chain && opens_chain && closes_link);
                    index += 2;
                }
                _ => {
                    targets.moved_unsure = true;
                    index += 1;
                }
            }
            continue;
        }
        if is_git(value) {
            let mut git_dir = dir.clone();
            index += 1;
            while let Some(option) = argv.get(index).filter(|token| token.value.starts_with('-')) {
                if GIT_LOCATION_SETTINGS.iter().any(|name| option.value.starts_with(name)) {
                    targets.certain = false;
                }
                if let Some(attached) = option.value.strip_prefix("-C").filter(|rest| !rest.is_empty()) {
                    match literal_shell_token(option.raw) {
                        true => git_dir = directory_after(&git_dir, attached, targets),
                        false => targets.certain = false,
                    }
                } else if GIT_OPTIONS_WITH_VALUE.contains(&option.value.as_str()) {
                    match argv.get(index + 1) {
                        Some(next) if option.value == "-C" && literal_shell_token(next.raw) => {
                            git_dir = directory_after(&git_dir, &next.value, targets);
                        }
                        Some(_) if option.value == "-C" => targets.certain = false,
                        _ => {}
                    }
                    index += 1;
                }
                index += 1;
            }
            targets.add(&git_dir);
            continue;
        }
        if mentions_git(value) && value != command {
            match depth {
                0 => {
                    targets.add(&dir);
                    targets.certain = false;
                }
                _ => collect_git_targets(value, &dir, depth - 1, targets),
            }
        }
        index += 1;
    }
}

/// The script a word hands to a shell to run, and where the words after it
/// start.
///
/// `eval` runs its words joined by spaces, and `sh -c` the word after the
/// option. Either is a command line of its own, whose names this reads as
/// it reads the outer one, whether or not its text says git. A script an
/// expansion builds is known only once the outer shell expands it, and it
/// may then hold any command: it comes back as `None`.
fn handed_script(command: &str, argv: &[command_lex::ArgvToken<'_>], index: usize) -> Option<(Option<String>, usize)> {
    let token = &argv[index];
    let end = simple_command_end(command, argv, index);
    let words = &argv[index + 1..end];
    if token.value == "eval" {
        let script = words.iter().all(|word| literal_shell_token(word.raw)).then(|| {
            words
                .iter()
                .map(|word| word.value.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        });
        return Some((script, end));
    }
    let name = token.value.rsplit('/').next().unwrap_or_default();
    if !SCRIPT_SHELLS.contains(&name) {
        return None;
    }
    let handoff = words
        .iter()
        .position(|word| word.value.starts_with('-') && !word.value.starts_with("--") && word.value.contains('c'))?;
    // Only `sh [-flags] -c script` is read. Any other word before the
    // script (a long option, an option's value, a redirection) or a
    // script that is not one plain word leaves the script unknown.
    let plain_flags = words[..=handoff].iter().all(|word| {
        word.value.len() > 1
            && word.value[1..]
                .bytes()
                .all(|byte| byte.is_ascii_alphabetic() && !b"oO".contains(&byte))
            && !word.value.starts_with("--")
            && literal_shell_token(word.raw)
    });
    let script = words
        .get(handoff + 1)
        .filter(|script| plain_flags && !script.value.starts_with('-') && literal_shell_token(script.raw))
        .map(|script| script.value.clone());
    Some((script, end))
}

/// Where the simple command that word `index` starts ends: at the next
/// operator, group mark or new line.
fn simple_command_end(command: &str, argv: &[command_lex::ArgvToken<'_>], index: usize) -> usize {
    (index + 1..argv.len())
        .find(|&next| {
            let gap = command.get(argv[next - 1].end..argv[next].start).unwrap_or_default();
            is_operator(&argv[next]) || is_group_mark(&argv[next]) || gap.contains('\n')
        })
        .unwrap_or(argv.len())
}

/// Which words of a command sit where a command's name goes.
///
/// A name the shell only knows once it expands it, `"$GIT"` or `` `which
/// git` ``, may be git, and nothing in the text says which repository's
/// programs it would start.
struct CommandNames<'command> {
    command: &'command str,
    /// Whether the next word is a command's name.
    expecting: bool,
    /// Whether the command so far is a prefix such as `sudo`, whose options
    /// may take the next word as their value.
    after_prefix: bool,
    /// Literal words still to pass over as an option's value.
    option_values: usize,
    /// Whether the next word is the path a redirection names.
    redirect_target: bool,
    /// Where the previous word ended, to see a new line between the two.
    previous_end: usize,
}

impl<'command> CommandNames<'command> {
    const fn new(command: &'command str) -> Self {
        Self {
            command,
            expecting: true,
            after_prefix: false,
            option_values: 0,
            redirect_target: false,
            previous_end: 0,
        }
    }

    const fn start_command(&mut self) {
        self.expecting = true;
        self.after_prefix = false;
        self.option_values = 0;
        self.redirect_target = false;
    }

    /// Whether word `index` of `argv` is a command's name that only an
    /// expansion gives.
    fn is_unknown(&mut self, argv: &[command_lex::ArgvToken<'_>], index: usize) -> bool {
        let token = &argv[index];
        let gap = self.command.get(self.previous_end..token.start).unwrap_or_default();
        self.previous_end = token.end;
        let separates = is_operator(token) || is_group_mark(token);
        if gap.contains('\n') || separates {
            self.start_command();
            if separates {
                return false;
            }
        }
        if !self.expecting {
            return false;
        }
        if self.redirect_target {
            self.redirect_target = false;
            return false;
        }
        if !token.quoted && command_lex::redirection_kind(&token.value).is_some() {
            self.redirect_target = true;
            return false;
        }
        let names_a_descriptor = !token.quoted
            && token.value.bytes().all(|byte| byte.is_ascii_digit())
            && argv.get(index + 1).is_some_and(|next| {
                next.start == token.end && !next.quoted && command_lex::redirection_kind(&next.value).is_some()
            });
        if names_a_descriptor || is_assignment(&token.value) {
            return false;
        }
        if !literal_shell_token(token.raw) {
            self.expecting = false;
            return true;
        }
        let value = token.value.as_str();
        if value.starts_with('-') {
            // The option may take the next word as its value: that word is
            // passed over, and the name may still come after it. An option is
            // never the value of the one before it.
            self.option_values = usize::from(self.after_prefix);
            return false;
        }
        if self.option_values > 0 {
            self.option_values -= 1;
            return false;
        }
        if !token.quoted && SHELL_KEYWORDS.contains(&value) {
            return false;
        }
        if COMMAND_PREFIXES.contains(&value) {
            self.after_prefix = true;
            return false;
        }
        self.expecting = false;
        false
    }
}

/// Whether `word` sets a variable for the command after it, `NAME=value`.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        name.chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

impl GitTargets {
    fn add(&mut self, dir: &Path) {
        if !self.dirs.iter().any(|known| known == dir) {
            self.dirs.push(dir.to_path_buf());
        }
    }
}

fn is_git(word: &str) -> bool {
    word == "git" || word.ends_with("/git")
}

fn is_and(token: &command_lex::ArgvToken<'_>) -> bool {
    !token.quoted && token.value == "&&"
}

/// Whether `command` is simple commands joined only by `&&`, so a directory
/// change in it holds for every word after it. A pipeline, a background job,
/// `;`, `||`, a new line, a subshell, a group or `popd` each end that.
fn command_is_one_and_chain(command: &str, argv: &[command_lex::ArgvToken<'_>]) -> bool {
    !command.contains('\n')
        && argv.iter().all(|token| {
            token.quoted
                || !(SCOPE_ENDS.contains(&token.value.as_str())
                    || token.value.contains(|c: char| SCOPE_BRACKETS.contains(c)))
        })
}

fn is_operator(token: &command_lex::ArgvToken<'_>) -> bool {
    !token.quoted && matches!(token.value.as_str(), "|" | "||" | "&&" | ";" | "&")
}

/// Whether `token` opens or closes a subshell or a group, after which a
/// command's name may come.
fn is_group_mark(token: &command_lex::ArgvToken<'_>) -> bool {
    !token.quoted && token.value.len() == 1 && SCOPE_BRACKETS.contains(token.value.as_str())
}

/// Whether any word of `text` could start git, splitting at whatever a shell
/// would split at. Over-matching only adds evidence.
fn mentions_git(text: &str) -> bool {
    text.split(|c: char| c.is_whitespace() || SHELL_WORD_BREAKS.contains(c))
        .any(is_git)
}

/// Where `git -C path` or `cd path` moves from `base`.
///
/// Git changes directory the way the system does, and so does `cd` once
/// `set -P` or `cd -P` asks it to, so a `..` after a link leaves the
/// directory the link points into, not the one the text names. Read without
/// asking the disk, such a path is only a guess.
fn directory_after(base: &Path, path: &str, targets: &mut GitTargets) -> PathBuf {
    if Path::new(path)
        .components()
        .any(|component| component == Component::ParentDir)
    {
        targets.moved_unsure = true;
    }
    join(base, path)
}

/// `base` joined with `path` the way `cd` would, without asking the disk.
fn join(base: &Path, path: &str) -> PathBuf {
    let mut joined = base.to_path_buf();
    for component in Path::new(path).components() {
        match component {
            Component::RootDir | Component::Prefix(_) => joined = PathBuf::from(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                joined.pop();
            }
            Component::Normal(name) => joined.push(name),
        }
    }
    joined
}

/// Extracts the branch operand from a direct `git push` command.
#[must_use]
pub fn direct_git_push_branch(command: &str) -> Option<String> {
    if command_lex::unsafe_compound_indicator(command) {
        return None;
    }
    let argv = command_lex::tokenize_argv(command).ok()?;
    if argv.len() < 4 || argv[0].value != "git" || argv[1].value != "push" {
        return None;
    }
    for token in &argv {
        if !token.quoted
            && (command_lex::redirection_kind(&token.value).is_some()
                || matches!(token.value.as_str(), "|" | "||" | "&&" | ";" | "&"))
        {
            return None;
        }
    }
    let branch = argv.last()?;
    if branch.value.is_empty()
        || branch.value.starts_with('-')
        || branch.value == "HEAD"
        || !literal_shell_token(branch.raw)
    {
        return None;
    }
    Some(branch.value.clone())
}

/// Whether a shell token is literal rather than expanded.
#[must_use]
pub fn literal_shell_token(raw: &str) -> bool {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for byte in raw.bytes() {
        if escaped {
            escaped = false;
            continue;
        }
        if byte == b'\\' && !in_single {
            escaped = true;
            continue;
        }
        if byte == b'\'' && !in_double {
            in_single = !in_single;
            continue;
        }
        if byte == b'"' && !in_single {
            in_double = !in_double;
            continue;
        }
        if in_single {
            continue;
        }
        if byte == b'$' || byte == b'`' {
            return false;
        }
        if !in_double && matches!(byte, b'*' | b'?' | b'[' | b'~') {
            return false;
        }
    }
    !escaped && !in_single && !in_double
}

#[cfg(test)]
mod tests;
