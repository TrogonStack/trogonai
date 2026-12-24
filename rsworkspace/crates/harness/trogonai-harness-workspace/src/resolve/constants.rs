/// Whitespace trimmed from a path argument.
///
/// Narrower than `char::is_whitespace` on purpose: `std.mem.trim` is handed this
/// exact set, and widening it would silently accept path components the
/// reference rejects.
pub(crate) const TRIMMED: [char; 4] = [' ', '\t', '\r', '\n'];

/// How many symlinks a create target may be chased through before the resolver
/// gives up and refuses.
pub(super) const MAX_LINK_HOPS: usize = 16;
