/// Where the list of teams an account reaches is asked for.
pub const TEAMS_ENDPOINT: &str = "https://api.vercel.com/v2/teams";

/// What is said when a person signed out here but the session outlives it.
pub const REMOTE_REVOCATION_WARNING: &str = "Warning: signed out locally, but the remote session could not be revoked.";

/// What the team question is introduced with.
///
/// Both ways of asking print it: the numbered list `trogonai-agent login` reads a typed
/// line against, and the arrow-key list of [`crate::team_picker`]. It is one
/// sentence rather than two copies because it is one question.
pub const TEAM_QUESTION_HEADING: &str = "\nSelect a Vercel team for AI Gateway:\n";

/// What a person is told about the team they are about to choose.
pub const TEAM_QUESTION_NOTICE: &str =
    "Model requests will use the selected team; Gateway access may still require billing or API setup.\n\n";

/// What a person is told when what they typed names no team on the list.
///
/// One sentence for a word and for a number past the end, which is what
/// [`TeamAnswer::NotOnTheList`] leaves them as.
pub const TEAM_ANSWER_RETRY: &str = "Enter a team number from the list.\n";
