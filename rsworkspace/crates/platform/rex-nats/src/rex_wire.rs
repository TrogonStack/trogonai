//! Tolerant readers for the Rex JSON shapes the adapter consumes.
//!
//! Rex may add fields at any revision. These helpers read the known fields and
//! ignore everything else, so a new Rex field cannot break normalization.

use buffa::{EnumValue, MessageField};
use serde_json::Value;
use trogonai_proto::rex::v1::{
    BlockPlacement, BlockSummary, LayoutState, SessionView, SplitDirection, SplitView, WindowView, layout_state,
};

fn string(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_owned)
}

fn u64_value(value: &Value, key: &str) -> Option<u64> {
    value.get(key)?.as_u64()
}

fn f64_values(value: &Value, key: &str) -> Vec<f64> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default()
}

fn direction(value: &Value) -> Option<EnumValue<SplitDirection>> {
    match value.get("direction")?.as_str()? {
        "horizontal" => Some(EnumValue::from(SplitDirection::Horizontal)),
        "vertical" => Some(EnumValue::from(SplitDirection::Vertical)),
        _ => None,
    }
}

pub(crate) fn block_summary(
    value: &Value,
    session_id: &str,
    default_window_id: Option<&str>,
    fallback_host_id: &str,
) -> Option<BlockSummary> {
    let block_id = string(value, "block_id")?;
    let window_id = string(value, "window_id").or_else(|| default_window_id.map(str::to_owned));
    let placement = match string(value, "placement").as_deref() {
        Some("detached") => BlockPlacement::Detached,
        Some("placed") => BlockPlacement::Placed,
        _ if window_id.is_some() => BlockPlacement::Placed,
        _ => BlockPlacement::Detached,
    };
    Some(BlockSummary {
        block_id: Some(block_id),
        session_id: Some(session_id.to_owned()),
        window_id,
        display_name: string(value, "label"),
        creator_name: string(value, "creator_name"),
        flavor: string(value, "flavor"),
        host_id: string(value, "host_id").or_else(|| Some(fallback_host_id.to_owned())),
        owner_client_id: string(value, "owner"),
        placement: Some(EnumValue::from(placement)),
    })
}

fn layout_state(value: &Value) -> Option<LayoutState> {
    if let Some(block_id) = string(value, "block_id") {
        return Some(LayoutState {
            node: Some(layout_state::Node::BlockId(block_id)),
            ..LayoutState::default()
        });
    }
    let split = value.get("split").unwrap_or(value);
    let split_id = string(split, "split_id")?;
    let before = split.get("before").and_then(layout_state);
    let after = split.get("after").and_then(layout_state);
    Some(LayoutState {
        node: Some(layout_state::Node::Split(Box::new(SplitView {
            split_id: Some(split_id),
            direction: direction(split),
            ratio: split.get("ratio").and_then(Value::as_f64),
            before: before.map(MessageField::some).unwrap_or_default(),
            after: after.map(MessageField::some).unwrap_or_default(),
        }))),
        ..LayoutState::default()
    })
}

fn window_view(value: &Value, session_id: &str, host_id: &str) -> Option<WindowView> {
    let window_id = string(value, "window_id")?;
    let layers = value
        .get("layers")
        .and_then(Value::as_array)
        .map(|layers| {
            layers
                .iter()
                .filter_map(|layer| {
                    let layer_id = string(layer, "layer_id")?;
                    let blocks = layer
                        .get("blocks")
                        .and_then(Value::as_array)
                        .map(|blocks| {
                            blocks
                                .iter()
                                .filter_map(|block| block_summary(block, session_id, Some(&window_id), host_id))
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(trogonai_proto::rex::v1::LayerView {
                        layer_id: Some(layer_id),
                        kind: string(layer, "kind"),
                        bounds: f64_values(layer, "bounds"),
                        layout: layer
                            .get("layout")
                            .and_then(layout_state)
                            .map(MessageField::some)
                            .unwrap_or_default(),
                        blocks,
                        state: string(layer, "state"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(WindowView {
        window_id: Some(window_id),
        display_name: string(value, "label"),
        focused_block_id: string(value, "focused_block_id"),
        zoomed_block_id: string(value, "zoomed_block_id"),
        tiled_zoomed_block_id: string(value, "tiled_zoomed_block_id"),
        layers,
    })
}

pub(crate) fn session_view(value: &Value, host_id: &str) -> Option<SessionView> {
    let session_id = string(value, "session_id")?;
    let windows = value
        .get("windows")
        .and_then(Value::as_array)
        .map(|windows| {
            windows
                .iter()
                .filter_map(|window| window_view(window, &session_id, host_id))
                .collect()
        })
        .unwrap_or_default();
    Some(SessionView {
        session_id: Some(session_id),
        display_name: string(value, "label"),
        revision: u64_value(value, "revision"),
        active_window_id: string(value, "active_window_id"),
        windows,
    })
}

pub(crate) fn block_list(value: &Value, session_id: &str, host_id: &str) -> Vec<BlockSummary> {
    value
        .get("blocks")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|block| block_summary(block, session_id, None, host_id))
                .collect()
        })
        .unwrap_or_default()
}

// A partial inventory would replace the live projection with a truncated
// baseline. Event enrichment can still use the tolerant readers above.
pub(crate) fn inventory<'a>(
    value: &'a Value,
    collection: &str,
    id: &str,
) -> Result<&'a [Value], crate::projection::StateSourceError> {
    let rows = value
        .get(collection)
        .and_then(Value::as_array)
        .ok_or_else(|| crate::projection::StateSourceError(format!("missing or invalid Rex {collection} array")))?;
    for row in rows {
        let valid = row.get(id).and_then(Value::as_str).is_some_and(|value| {
            let Some((kind, key)) = value.split_once(':') else {
                return false;
            };
            match (id, kind) {
                ("session_id", "session") => crate::subjects::SessionKey::new(key).is_ok(),
                ("window_id", "window") => crate::subjects::WindowKey::new(key).is_ok(),
                ("block_id", "block") => crate::subjects::BlockKey::new(key).is_ok(),
                ("layer_id", "layer") => !key.is_empty(),
                _ => false,
            }
        });
        if !valid {
            return Err(crate::projection::StateSourceError(format!(
                "invalid Rex {id} in {collection}"
            )));
        }
    }
    Ok(rows)
}

fn optional_inventory<'a>(
    value: &'a Value,
    collection: &str,
    id: &str,
) -> Result<&'a [Value], crate::projection::StateSourceError> {
    if value.get(collection).is_none() {
        return Ok(&[]);
    }
    inventory(value, collection, id)
}

pub(crate) fn inventory_view(
    value: &Value,
    host_id: &str,
    session_id: &str,
) -> Result<SessionView, crate::projection::StateSourceError> {
    for window in optional_inventory(value, "windows", "window_id")? {
        for layer in optional_inventory(window, "layers", "layer_id")? {
            optional_inventory(layer, "blocks", "block_id")?;
        }
    }
    session_view(value, host_id)
        .filter(|view| view.session_id.as_deref() == Some(session_id) && view.revision.is_some())
        .ok_or_else(|| crate::projection::StateSourceError("invalid session view during rebuild".to_owned()))
}

#[cfg(test)]
mod tests;
