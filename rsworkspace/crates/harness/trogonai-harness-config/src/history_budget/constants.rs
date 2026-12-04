/// The history budget for a model whose context window nobody has stated.
pub const DEFAULT_HISTORY_CONTEXT_BUDGET_TOKENS: usize = 24_000;

/// The share of the usable window history may occupy.
///
/// A quarter, so the prompt, the tools, and the turn's own work still fit
/// beside it.
pub const HISTORY_CONTEXT_BUDGET_WINDOW_DIVISOR: usize = 4;
