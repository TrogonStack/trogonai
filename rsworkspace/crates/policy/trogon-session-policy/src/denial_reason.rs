#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenialReason {
    SessionClosed,
    NewSessionRequired,
    RouteUndeclared,
    ToolUndeclared,
    ShellDisabled,
    PayloadLimit,
    CommandShape,
    BudgetExhausted,
    ReviewVeto,
    ReviewUnavailable,
}
