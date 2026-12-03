use http::StatusCode;

use super::super::ReadError;

pub(super) const FORBIDDEN: ReadError = ReadError(
    StatusCode::FORBIDDEN,
    "forbidden",
    "the inbox requires a registered connector with current exact-channel opt-in",
);
pub(super) const MISSING: ReadError = ReadError(
    StatusCode::NOT_FOUND,
    "no_item",
    "no inbox event is waiting for this token",
);
