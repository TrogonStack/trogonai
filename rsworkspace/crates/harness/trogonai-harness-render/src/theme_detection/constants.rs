use super::*;

/// The variable a person overrides the detected theme with.
pub(super) const THEME_VARIABLE: &str = "TROGONAI_AGENT_THEME";

/// The variable some terminals set to name their own colors.
pub(super) const COLORFGBG_VARIABLE: &str = "COLORFGBG";

/// How long trogonai waits for a terminal to answer the background query.
pub(super) const BACKGROUND_QUERY_TIMEOUT: Duration = Duration::from_millis(200);

/// How much of a terminal's reply trogonai will hold.
///
/// Room for the longest background reply plus a full device attributes list: a terminal that says more than this has its reply cut, and a cut reply is not a reply [`theme_protocol::parse_osc11_response`] accepts.
pub(super) const REPLY_LIMIT: usize = 192;
