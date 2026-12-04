/// The most body a fetch will hold, however the response is framed.
pub const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;

/// The most head a response may spend, across every interim response.
pub const MAX_HEADER_BYTES: usize = 64 * 1024;
