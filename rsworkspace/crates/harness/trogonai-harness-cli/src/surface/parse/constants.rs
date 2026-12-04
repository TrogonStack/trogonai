//! Constants for the `surface::parse` module.

/// Prefix of the top-level flag that names a resume target directly, as in
/// `trogonai-agent --resume-2026-01-01`.
pub(super) const RESUME_ID_ALIAS_PREFIX: &str = "--resume-";

/// The flag that relaunches into interactive mode after an upgrade.
pub(crate) const UPGRADE_RELAUNCH_ARG: &str = "--upgrade-relaunch";

/// The one resume alias that asks which session to open. Every other
/// spelling names its target, so it resumes without a prompt.
pub(super) const RESUME_PICKER_ALIAS: &str = "-r";

/// Usage line for `--record` used outside interactive startup.
pub const RECORD_MODIFIER_USAGE: &str = "usage: trogonai-agent --record is only supported for interactive startup\n";

/// Usage line for a malformed `--version` invocation.
pub(super) const VERSION_USAGE: &str = "usage: trogonai-agent --version\n";
