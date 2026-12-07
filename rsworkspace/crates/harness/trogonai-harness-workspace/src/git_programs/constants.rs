/// Config keys, as `section.key` in lower case, whose value names a program
/// git starts, or a command line it hands to a shell.
pub(super) const PROGRAM_KEYS: &[&str] = &[
    "core.fsmonitor",
    "core.hookspath",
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
    "credential.helper",
    "gpg.program",
    "filter.clean",
    "filter.smudge",
    "filter.process",
    "diff.command",
    "diff.textconv",
    "merge.driver",
];

/// Keys that pull in further config this reader does not follow, so the
/// reviewer knows there is config it was not shown.
pub(super) const INCLUDE_KEYS: &[&str] = &["include.path", "includeif.path"];

/// A remote URL or URL rewrite in this transport hands the rest to a shell.
pub(super) const SHELL_TRANSPORT_PREFIX: &str = "ext::";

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

/// How long one listed setting may be once escaped; a longer one is cut.
pub(super) const MAX_SETTING_BYTES: usize = 1024;
