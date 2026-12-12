/// The most links one connector message keeps.
pub(super) const MAX_LINKS: usize = 10;
/// The most mentioned users one connector message keeps.
pub(super) const MAX_MENTIONED: usize = 50;
pub(super) const MAX_URL: usize = 4000;
pub(super) const MAX_AUTHOR: usize = 256;
pub(super) const MAX_TEXT: usize = 10000;
pub(super) const MAX_LINK_FILES: usize = 20;
pub(super) const MAX_FILE_NAME: usize = 1000;
/// The longest Slack file id a reference keeps.
pub(super) const MAX_FILE_ID: usize = 128;
/// The longest Slack team id a reference keeps.
pub(super) const MAX_TEAM_ID: usize = 128;
/// Splits the edit revision from the links revision in the source context a
/// Slack message keeps: `<edit ts>` alone, or `<edit ts>/<links ts>`.
pub(super) const LINKS_REVISION_SEPARATOR: char = '/';
