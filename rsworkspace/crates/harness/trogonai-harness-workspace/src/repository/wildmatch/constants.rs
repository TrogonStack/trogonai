/// Recursive steps one match may take.
///
/// Git's algorithm backtracks exponentially on patterns such as many chained
/// `**/`, and a repository chooses its own ignore patterns, so a match that
/// runs out counts as no match: the path is listed rather than hidden, and the
/// cost per path stays bounded. Ordinary patterns need a small fraction of
/// this.
pub(crate) const MAX_MATCH_STEPS: u32 = 20_000;
