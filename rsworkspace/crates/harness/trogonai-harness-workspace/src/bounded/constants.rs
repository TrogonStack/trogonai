/// How many links one resolution may be chased through before it is refused.
///
/// Matches `max_symbolic_link_expansions`. Counted across the whole resolution
/// rather than per restart, because a cycle spread over two links expands
/// forever while no single restart ever looks unusual.
pub const MAX_SYMBOLIC_LINK_EXPANSIONS: usize = 40;
