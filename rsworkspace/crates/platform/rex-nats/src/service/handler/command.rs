use serde::Serialize;

use super::mapping::{Layout, Window};

#[derive(Serialize)]
pub(super) struct CreateSession<'a> {
    pub(super) label: Option<String>,
    pub(super) initial_windows: Vec<Window<'a>>,
    pub(super) idempotency_key: Option<String>,
}

#[derive(Serialize)]
pub(super) struct NewWindow<'a> {
    pub(super) session_id: &'a str,
    pub(super) window_label: Option<String>,
    pub(super) layout: Option<Layout<'a>>,
    pub(super) focus: bool,
    pub(super) idempotency_key: Option<String>,
}

#[derive(Serialize)]
pub(super) struct NewSplit<'a> {
    pub(super) session_id: &'a str,
    pub(super) anchor_id: Option<String>,
    pub(super) window_id: Option<String>,
    pub(super) direction: Option<&'static str>,
    pub(super) side: Option<&'static str>,
    pub(super) layout: Option<Layout<'a>>,
    pub(super) ratio: Option<f64>,
    pub(super) focus: bool,
    pub(super) idempotency_key: Option<String>,
}

#[derive(Serialize)]
pub(super) struct SetLabel<'a> {
    pub(super) session_id: &'a str,
    pub(super) label: Option<String>,
    pub(super) expected_revision: Option<u64>,
}

#[derive(Serialize)]
pub(super) struct SetWindowLabel<'a> {
    pub(super) session_id: &'a str,
    pub(super) window_id: &'a str,
    pub(super) label: Option<String>,
    pub(super) expected_revision: Option<u64>,
}

#[derive(Serialize)]
pub(super) struct SetBlockLabel<'a> {
    pub(super) session_id: &'a str,
    pub(super) block_id: &'a str,
    pub(super) label: Option<String>,
    pub(super) expected_revision: Option<u64>,
}
