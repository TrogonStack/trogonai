use std::time::Duration;

/// The variable that turns the integration off.
pub const OPT_OUT_VARIABLE: &str = "TROGONAI_AGENT_HERDR";

/// The variable naming the socket the multiplexer listens on.
pub const SOCKET_VARIABLE: &str = "HERDR_SOCKET_PATH";

/// The variable naming the pane the runtime is reporting about.
pub const PANE_VARIABLE: &str = "HERDR_PANE_ID";

/// How long the multiplexer's one-line answer is worth waiting for.
///
/// The wait is what serializes rapid-fire reports; the ceiling is what keeps a hung peer from
/// being the runtime's problem.
pub const REPLY_BUDGET: Duration = Duration::from_millis(250);
