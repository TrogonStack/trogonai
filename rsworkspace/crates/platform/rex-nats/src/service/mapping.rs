use buffa::MessageField;
use buffa_types::google::protobuf::Struct;
use grpc_nats_micro::ServiceFault;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use trogonai_proto::rex::v1::{
    __buffa::oneof::layout_node::Node, BlockPlacement, BlockSummary, InitialWindow, LayoutNode, ListBlocksRequest,
    ProgramStatusRecord, SessionSnapshot, WindowSummary, WindowView,
};

use crate::events::{ProcessIdentityWire, parse_timestamp, process_identity};

use super::fault::request_malformed;

pub(crate) fn json_string(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

pub(crate) fn json_u64(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

pub(crate) fn json_bool(value: &Value, key: &str) -> Option<bool> {
    value.get(key).and_then(Value::as_bool)
}

pub(crate) fn window_summaries(snapshot: &SessionSnapshot) -> Vec<WindowSummary> {
    let Some(view) = snapshot.view.as_option() else {
        return Vec::new();
    };
    let active_window = view.active_window_id.as_deref();
    view.windows
        .iter()
        .map(|window| window_summary(window, active_window))
        .collect()
}

fn window_summary(view: &WindowView, active_window: Option<&str>) -> WindowSummary {
    let block_ids = view
        .layers
        .iter()
        .flat_map(|layer| layer.blocks.iter())
        .filter_map(|block| block.block_id.clone())
        .collect();
    WindowSummary {
        window_id: view.window_id.clone(),
        display_name: view.display_name.clone(),
        focused_block_id: view.focused_block_id.clone(),
        block_ids,
        active: Some(active_window == view.window_id.as_deref()),
    }
}

pub(crate) fn block_summaries(
    snapshot: &SessionSnapshot,
    request: &ListBlocksRequest,
) -> Result<Vec<BlockSummary>, ServiceFault> {
    let window = request.window_id.as_deref().filter(|id| !id.is_empty());
    let placement = request
        .placement
        .as_ref()
        .map(|value| value.as_known().ok_or_else(request_malformed))
        .transpose()?
        .filter(|value| *value != BlockPlacement::BLOCK_PLACEMENT_UNSPECIFIED);
    Ok(snapshot
        .blocks
        .iter()
        .filter_map(|state| state.block.as_option())
        .filter(|block| window.is_none_or(|id| block.window_id.as_deref() == Some(id)))
        .filter(|block| placement.is_none_or(|value| block.placement == Some(value.into())))
        .cloned()
        .collect())
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Layout<'a> {
    Block {
        #[serde(skip_serializing_if = "Option::is_none")]
        flavor: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        options: Option<Value>,
    },
    Split {
        direction: Option<&'static str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        ratio: Option<f64>,
        before: Option<Box<Layout<'a>>>,
        after: Option<Box<Layout<'a>>>,
    },
}

pub(super) fn layout(node: &LayoutNode) -> Option<Layout<'_>> {
    match node.node.as_ref()? {
        Node::Block(block) => Some(Layout::Block {
            flavor: block.flavor.as_deref(),
            label: block.display_name.as_deref(),
            options: block.options.as_option().map(struct_json),
        }),
        Node::Split(split) => Some(Layout::Split {
            direction: split
                .direction
                .as_ref()
                .and_then(|value| value.as_known())
                .map(split_direction_name),
            ratio: split.ratio,
            before: split.before.as_option().and_then(layout).map(Box::new),
            after: split.after.as_option().and_then(layout).map(Box::new),
        }),
    }
}

fn struct_json(value: &Struct) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

pub(super) fn split_direction_name(value: trogonai_proto::rex::v1::SplitDirection) -> &'static str {
    match value {
        trogonai_proto::rex::v1::SplitDirection::HORIZONTAL => "horizontal",
        trogonai_proto::rex::v1::SplitDirection::VERTICAL => "vertical",
        trogonai_proto::rex::v1::SplitDirection::SPLIT_DIRECTION_UNSPECIFIED => "",
    }
}

#[derive(Serialize)]
pub(super) struct Window<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    window_label: Option<&'a str>,
    layout: Option<Layout<'a>>,
}

pub(super) fn initial_windows(windows: &[InitialWindow]) -> Vec<Window<'_>> {
    windows
        .iter()
        .map(|window| Window {
            window_label: window.display_name.as_deref(),
            layout: window.layout.as_option().and_then(layout),
        })
        .collect()
}

pub(crate) fn program_status_records(value: &Value) -> Vec<ProgramStatusRecord> {
    value
        .get("records")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|record| ProgramStatusRecord {
            record_id: json_string(record, "id").or_else(|| json_string(record, "record_id")),
            root: json_bool(record, "root"),
            state: json_string(record, "state"),
            kind: json_string(record, "kind"),
            app: json_string(record, "app"),
            effective_app: json_string(record, "effective_app"),
            title: json_string(record, "title"),
            msg: json_string(record, "msg"),
            progress: record
                .get("progress")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok()),
            owner: record
                .get("owner")
                .and_then(|owner| ProcessIdentityWire::deserialize(owner).ok())
                .map(process_identity)
                .map(MessageField::some)
                .unwrap_or_default(),
            updated_at: record
                .get("updated_at")
                .and_then(Value::as_str)
                .and_then(parse_timestamp)
                .map(MessageField::some)
                .unwrap_or_default(),
        })
        .collect()
}
