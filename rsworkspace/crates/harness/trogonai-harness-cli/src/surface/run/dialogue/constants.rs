//! Constants for the `surface::run::dialogue` module.

pub(super) const LOGIN_ACCESS_DENIED: &str = "trogonai-agent login: authorization denied\n";

pub(super) const LOGIN_EXPIRED: &str = "trogonai-agent login: authorization expired; run trogonai-agent login again\n";

pub(super) const LOGIN_FAILED: &str = "trogonai-agent login: failed to sign in\n";

pub(super) const TEAMS_NO_SESSION: &str = "trogonai-agent teams: run trogonai-agent login first\n";

pub(super) const TEAMS_SESSION_CHANGED: &str = "trogonai-agent teams: authentication changed; try again\n";

pub(super) const TEAMS_REQUEST_FAILED: &str = "trogonai-agent teams: failed to list Vercel teams\n";

pub(super) const TEAMS_NO_TEAM_SELECTED: &str = "trogonai-agent teams: no team selected\n";

pub(super) const TEAMS_ACCESS_DENIED: &str = "trogonai-agent teams: authorization denied\n";

pub(super) const TEAMS_FAILED: &str = "trogonai-agent teams: failed to switch team\n";
