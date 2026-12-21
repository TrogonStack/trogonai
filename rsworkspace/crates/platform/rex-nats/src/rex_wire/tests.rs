use buffa::EnumValue;
use serde_json::json;
use trogonai_proto::rex::v1::{BlockPlacement, SplitDirection, layout_state};

use super::*;

#[test]
fn session_view_reads_windows_layers_and_blocks() {
    let value = json!({
        "session_id": "session:8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01",
        "label": "work",
        "revision": 42,
        "active_window_id": "window:3173db30-c5f2-4c89-b344-d9a4fd7db621",
        "future": "ignored",
        "windows": [{
            "window_id": "window:3173db30-c5f2-4c89-b344-d9a4fd7db621",
            "label": "editor",
            "focused_block_id": "block:018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3",
            "layers": [{
                "layer_id": "layer:1",
                "kind": "tiling",
                "bounds": [0.0, 0.0, 1.0, 1.0],
                "layout": {"block_id": "block:018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3"},
                "blocks": [{
                    "block_id": "block:018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3",
                    "window_id": "window:3173db30-c5f2-4c89-b344-d9a4fd7db621",
                    "label": "shell",
                    "creator_name": "com.superlogical.terminal",
                    "flavor": "com.superlogical.terminal.shell",
                    "host_id": "rex-host-a",
                    "owner": "client:1"
                }],
                "state": "active"
            }]
        }]
    });

    let session_id = value["session_id"].as_str().expect("session id");
    let view = inventory_view(&value, "fallback-host", session_id).expect("view");
    assert_eq!(
        view.session_id.as_deref(),
        Some("session:8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01")
    );
    assert_eq!(view.display_name.as_deref(), Some("work"));
    assert_eq!(view.revision, Some(42));
    assert_eq!(view.windows.len(), 1);
    let window = &view.windows[0];
    assert_eq!(window.display_name.as_deref(), Some("editor"));
    assert_eq!(window.layers.len(), 1);
    let block = &window.layers[0].blocks[0];
    assert_eq!(
        block.block_id.as_deref(),
        Some("block:018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3")
    );
    assert_eq!(block.display_name.as_deref(), Some("shell"));
    assert_eq!(block.host_id.as_deref(), Some("rex-host-a"));
    assert_eq!(block.owner_client_id.as_deref(), Some("client:1"));
    assert_eq!(block.placement, Some(EnumValue::from(BlockPlacement::Placed)));
}

#[test]
fn split_layouts_are_read_recursively() {
    let value = json!({
        "session_id": "session:s",
        "label": "work",
        "revision": 1,
        "windows": [{
            "window_id": "window:w",
            "label": "tab",
            "layers": [{
                "layer_id": "layer:1",
                "layout": {
                    "split": {
                        "split_id": "split:1",
                        "direction": "vertical",
                        "ratio": 0.25,
                        "before": {"block_id": "block:a"},
                        "after": {"split": {
                            "split_id": "split:2",
                            "direction": "horizontal",
                            "ratio": 0.5,
                            "before": {"block_id": "block:b"},
                            "after": {"block_id": "block:c"}
                        }}
                    }
                }
            }]
        }]
    });

    let view = inventory_view(&value, "host", "session:s").expect("view");
    let layout = view.windows[0].layers[0].layout.as_option().expect("layout");
    let Some(layout_state::Node::Split(split)) = &layout.node else {
        panic!("expected split, got {:?}", layout.node);
    };
    assert_eq!(split.split_id.as_deref(), Some("split:1"));
    assert_eq!(split.direction, Some(EnumValue::from(SplitDirection::Vertical)));
    assert_eq!(split.ratio, Some(0.25));
    let before = split.before.as_option().expect("before");
    assert!(matches!(before.node, Some(layout_state::Node::BlockId(ref id)) if id == "block:a"));
    let after = split.after.as_option().expect("after");
    let Some(layout_state::Node::Split(inner)) = &after.node else {
        panic!("expected nested split, got {:?}", after.node);
    };
    assert_eq!(inner.split_id.as_deref(), Some("split:2"));
}

#[test]
fn block_list_marks_detached_blocks_and_uses_the_host_fallback() {
    let value = json!({
        "blocks": [
            {
                "block_id": "block:placed",
                "window_id": "window:w",
                "label": "placed",
                "creator_name": "com.superlogical.terminal",
                "flavor": "com.superlogical.terminal.shell"
            },
            {
                "block_id": "block:detached",
                "label": "detached",
                "placement": "detached"
            },
            {"future": true}
        ]
    });

    let blocks = block_list(&value, "session:s", "host-a");
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0].block_id.as_deref(), Some("block:placed"));
    assert_eq!(blocks[0].session_id.as_deref(), Some("session:s"));
    assert_eq!(blocks[0].host_id.as_deref(), Some("host-a"));
    assert_eq!(blocks[0].placement, Some(EnumValue::from(BlockPlacement::Placed)));
    assert_eq!(blocks[1].block_id.as_deref(), Some("block:detached"));
    assert_eq!(blocks[1].window_id, None);
    assert_eq!(blocks[1].placement, Some(EnumValue::from(BlockPlacement::Detached)));
}

#[test]
fn missing_block_ids_are_skipped() {
    assert!(block_list(&json!({"blocks": [{"label": "nameless"}]}), "session:s", "host").is_empty());
}

#[test]
fn inventory_allows_omitted_optional_windows_but_rejects_malformed_children() {
    let mut value = json!({"session_id":"session:s","revision":0});
    assert!(
        inventory_view(&value, "host", "session:s")
            .expect("no windows")
            .windows
            .is_empty()
    );
    for windows in [
        json!([{"window_id":"window:w","layers":[null]}]),
        json!([{"window_id":"window:w","layers":[{"layer_id":"layer:1","blocks":[{}]}]}]),
        json!([{"window_id":"window:w","layers":"bad"}]),
    ] {
        value["windows"] = windows;
        assert!(inventory_view(&value, "host", "session:s").is_err());
    }
}

#[test]
fn inventory_rejects_malformed_or_mismatched_session_headers() {
    for reply in [
        json!(["session:s", 1]),
        json!({"session_id": "session:s"}),
        json!({"session_id": "session:s", "revision": "1"}),
        json!({"session_id": "session:other", "revision": 1}),
    ] {
        assert!(inventory_view(&reply, "host", "session:s").is_err());
    }
}
