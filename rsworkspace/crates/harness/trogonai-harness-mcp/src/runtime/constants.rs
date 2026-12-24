/// How many reachable tools a request for an unknown name is answered with.
pub const NEAREST_TOOLS: usize = 3;

/// Longest unknown name that is searched for, in bytes: past what any tool is
/// named, a "name" is no guess at one.
pub const LONGEST_GUESS_BYTES: usize = 256;
