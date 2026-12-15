/// Config keys, as `section.key` in lower case, whose value names a program
/// git starts, or a command line it hands to a shell.
pub(super) const PROGRAM_KEYS: &[&str] = &[
    "core.fsmonitor",
    "core.hookspath",
    "core.alternaterefscommand",
    "core.sshcommand",
    "core.gitproxy",
    "core.askpass",
    "core.pager",
    "core.editor",
    "credential.helper",
    "gpg.program",
    "diff.external",
    "sequence.editor",
];

/// Keys, as `section.key`, that run a program whatever their subsection:
/// `remote.<name>.uploadpack`, `filter.<driver>.clean`, and so on.
pub(super) const SUBSECTION_PROGRAM_KEYS: &[&str] = &[
    "remote.uploadpack",
    "remote.receivepack",
    "remote.vcs",
    "credential.helper",
    "gpg.program",
    "filter.clean",
    "filter.smudge",
    "filter.process",
    "diff.command",
    "diff.textconv",
    "merge.driver",
    "difftool.cmd",
    "difftool.path",
    "mergetool.cmd",
    "mergetool.path",
    "browser.cmd",
    "browser.path",
    "man.cmd",
    "man.path",
];

/// Keys that pull in further config this reader does not follow, so the
/// reviewer knows there is config it was not shown.
pub(super) const INCLUDE_KEYS: &[&str] = &["include.path", "includeif.path"];

/// URL schemes git reaches without starting a helper of the repository's
/// choosing: its own transports, and the http helpers that ship with it.
pub(super) const BUILT_IN_URL_SCHEMES: &[&str] = &[
    "http", "https", "ftp", "ftps", "ssh", "git", "file", "git+ssh", "ssh+git",
];

/// The file naming the commit a repository is on.
pub(super) const HEAD_FILE: &str = "HEAD";

/// How much of `HEAD` git reads when it decides whether a directory is a
/// repository.
pub(super) const HEAD_READ_BYTES: usize = 255;

/// What git skips between `ref:` and the name: its own idea of a space,
/// which leaves out the vertical tab and form feed C's includes.
pub(super) const HEAD_SPACES: &[u8] = b" \t\n\r";

/// How a `HEAD` that names a branch starts.
pub(super) const SYMBOLIC_REF_PREFIX: &str = "ref:";

/// Where every branch and tag a `HEAD` may name lives.
pub(super) const REFS_PREFIX: &str = "refs/";

/// How many hex digits start a `HEAD` that names a commit outright: a SHA-1
/// id is this long, and a SHA-256 one starts with as many.
pub(super) const OBJECT_ID_HEX_DIGITS: usize = 40;

/// The directories a bare repository holds besides `HEAD`.
pub(super) const BARE_REPOSITORY_DIRS: &[&str] = &["objects", "refs"];

/// Keys whose value is a URL a remote may be fetched from or pushed to.
pub(super) const URL_KEYS: &[&str] = &["remote.url", "remote.pushurl"];

/// The setting value that leaves `core.fsmonitor` off.
pub(super) const FSMONITOR_OFF: &str = "false";

/// The suffix git gives the example hooks it installs and never runs.
pub(super) const SAMPLE_HOOK_SUFFIX: &str = ".sample";

/// How many settings and hooks are listed before the rest are only counted.
pub(super) const MAX_ENTRIES: usize = 32;

/// How large a config file is read; a larger one is reported unread.
pub(super) const MAX_CONFIG_BYTES: usize = 64 * 1024;
