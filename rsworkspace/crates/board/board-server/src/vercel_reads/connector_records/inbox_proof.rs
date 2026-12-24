use board_runtime::pull_watchers::InboxLease;
use http::HeaderMap;

use super::{INVALID, ReadError};

fn header<'a>(headers: &'a HeaderMap, name: &str, max: usize) -> Result<Option<&'a str>, ReadError> {
    let mut values = headers.get_all(name).iter();
    let Some(value) = values.next() else { return Ok(None) };
    if values.next().is_some() {
        return Err(INVALID);
    }
    let value = value.to_str().map_err(|_| INVALID)?;
    if value.is_empty() || value.len() > max || !value.bytes().all(|byte| byte.is_ascii_graphic() && byte != b',') {
        return Err(INVALID);
    }
    Ok(Some(value))
}

pub(super) fn parse(headers: &HeaderMap) -> Result<Option<InboxLease<'_>>, ReadError> {
    match (
        header(headers, "x-board-inbox-id", 128)?,
        header(headers, "x-board-inbox-lease", 64)?,
    ) {
        (None, None) => Ok(None),
        (Some(id), Some(lease)) => Ok(Some(InboxLease { id, lease })),
        _ => Err(INVALID),
    }
}
