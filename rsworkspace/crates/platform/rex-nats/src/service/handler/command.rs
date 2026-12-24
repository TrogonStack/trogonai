use serde::Serialize;
use serde_json::Value;

use super::mapping::{Layout, Window};
use crate::rex_client::{RexClientError, params};

// Rex can retain a create key across adapter upgrades. The original key input
// included explicit nulls even where the Rex wire protocol requires omission.
pub(super) trait CreateCommand: Serialize {
    const NULL_FIELDS: &'static [&'static str];

    fn key_operation(&self) -> Result<Value, RexClientError> {
        let mut operation = params::to_json(self)?;
        let fields = operation
            .as_object_mut()
            .ok_or_else(|| RexClientError::Protocol("expected a Rex create object".to_owned()))?;
        fields.insert("idempotency_key".to_owned(), Value::Null);
        for &name in Self::NULL_FIELDS {
            fields.entry(name).or_insert(Value::Null);
        }
        if let Some(layout) = fields.get_mut("layout") {
            restore_split_ratios(layout);
        }
        if let Some(Value::Array(windows)) = fields.get_mut("initial_windows") {
            for window in windows.iter_mut().filter_map(Value::as_object_mut) {
                window.entry("window_label").or_insert(Value::Null);
                if let Some(layout) = window.get_mut("layout") {
                    restore_split_ratios(layout);
                }
            }
        }
        operation.sort_all_objects();
        Ok(operation)
    }
}

// Block options are caller data, even when they contain fields named "split".
fn restore_split_ratios(layout: &mut Value) {
    let Some(Value::Object(split)) = layout.get_mut("split") else {
        return;
    };
    split.entry("ratio").or_insert(Value::Null);
    for side in ["before", "after"] {
        if let Some(child) = split.get_mut(side) {
            restore_split_ratios(child);
        }
    }
}

#[derive(Serialize)]
pub(super) struct CreateSession<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) label: Option<String>,
    pub(super) initial_windows: Vec<Window<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) idempotency_key: Option<String>,
}

impl CreateCommand for CreateSession<'_> {
    const NULL_FIELDS: &'static [&'static str] = &["label"];
}

#[derive(Serialize)]
pub(super) struct NewWindow<'a> {
    pub(super) session_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) window_label: Option<String>,
    pub(super) layout: Option<Layout<'a>>,
    pub(super) focus: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) idempotency_key: Option<String>,
}

impl CreateCommand for NewWindow<'_> {
    const NULL_FIELDS: &'static [&'static str] = &["window_label"];
}

#[derive(Serialize)]
pub(super) struct NewSplit<'a> {
    pub(super) session_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) anchor_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) window_id: Option<String>,
    pub(super) direction: Option<&'static str>,
    pub(super) side: Option<&'static str>,
    pub(super) layout: Option<Layout<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) ratio: Option<f64>,
    pub(super) focus: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) idempotency_key: Option<String>,
}

impl CreateCommand for NewSplit<'_> {
    const NULL_FIELDS: &'static [&'static str] = &["anchor_id", "window_id", "ratio"];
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
