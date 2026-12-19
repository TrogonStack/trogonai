use serde::Serialize;
use serde_json::Value;

use super::RexClientError;

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Empty {}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Session<'a> {
    pub(crate) session_id: &'a str,
}

#[derive(Serialize)]
pub(crate) struct SessionDestroy<'a> {
    pub(crate) session_id: &'a str,
    pub(crate) undoable: bool,
}

#[derive(Serialize)]
pub(crate) struct SessionCloseWindow<'a> {
    pub(crate) session_id: &'a str,
    pub(crate) window_id: &'a str,
    pub(crate) undoable: bool,
}

#[derive(Serialize)]
pub(crate) struct BlockClose<'a> {
    pub(crate) session_id: &'a str,
    pub(crate) block_id: &'a str,
    pub(crate) keep_last: bool,
    pub(crate) undoable: bool,
}

#[derive(Serialize)]
pub(super) struct SessionSetLabel<'a> {
    pub(super) session_id: &'a str,
    pub(super) label: &'a str,
}

#[derive(Serialize)]
pub(super) struct SessionSetWindowLabel<'a> {
    pub(super) session_id: &'a str,
    pub(super) window_id: &'a str,
    pub(super) label: &'a str,
}

#[derive(Serialize)]
pub(super) struct SessionSetBlockLabel<'a> {
    pub(super) session_id: &'a str,
    pub(super) block_id: &'a str,
    pub(super) label: &'a str,
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Terminal<'a, T> {
    pub(crate) session_id: &'a str,
    pub(crate) block_id: &'a str,
    pub(crate) args: T,
}

#[derive(Serialize)]
pub(crate) struct Format<'a> {
    pub(crate) format: &'a str,
    pub(crate) trim: bool,
    pub(crate) unwrap: bool,
    pub(crate) max_bytes: u32,
}

#[derive(Serialize)]
pub(crate) struct BlobRead {
    pub(crate) id: u64,
    pub(crate) offset: u64,
    pub(crate) max_bytes: u32,
}

#[derive(Serialize)]
pub(crate) struct Write<'a> {
    pub(crate) data: &'a str,
}

pub(crate) fn to_json(value: impl Serialize) -> Result<Value, RexClientError> {
    serde_json::to_value(value).map_err(|error| RexClientError::Protocol(format!("invalid Rex request: {error}")))
}
