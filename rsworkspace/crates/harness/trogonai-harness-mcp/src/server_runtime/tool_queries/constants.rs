/// What a listing sent back while the catalogs are still being built.
pub(super) const DISCOVERING_LISTING: &str = "{\"tools\":[],\"count\":0,\"state\":\"discovering\",\"retryable\":true}";

/// What a scoped search returns when the named server is not configured.
pub(super) const SERVER_NOT_FOUND_LISTING: &str = "{\"tools\":[],\"count\":0,\"total_matches\":0,\"more_available\":false,\"next_cursor\":null,\"state\":\"server_not_found\"}";

/// How much of a server's own description a program is shown.
pub(super) const DIRECTORY_SERVER_DESCRIPTION_BYTES: usize = 200;
