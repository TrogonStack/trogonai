//! Command presentation preserves semantic distinctions across live and saved output.

#![allow(clippy::panic, clippy::unwrap_used)]

use trogonai_harness_gateway::{Capabilities, GatewayMetadata, ModelFeatures};
use trogonai_harness_output::tool_activity::ActivityProjection;
use trogonai_harness_render::facade::RenderTheme;
use trogonai_harness_render::footer_model_menu::{compose_model_menu_row, menu_row_count};
use trogonai_harness_render::footer_render_input::{
    ModelMenuItem, ModelMenuLoadState, ModelMenuSource, model_menu_projection,
};
use trogonai_harness_render::question_ui::compose_question_resolutions;
use trogonai_harness_render::tool_group_projection::{self, ProjectionAction, SummaryStyle};
use trogonai_harness_render::transcript_blocks::Styles;
use trogonai_harness_render::transcript_blocks::{RawEntryClass, ToolDetailRecord, TranscriptEntry};
use trogonai_harness_types::ToolActivityKind;
use trogonai_harness_types::service_tier::PremiumLatencyCapability;
use trogonai_harness_types::{ModelId, ToolOutcomeKind};

#[test]
fn cancelled_questions_and_live_and_saved_tools_use_the_compact_marker() {
    let question = compose_question_resolutions(&[], true, 80, &RenderTheme::default());
    let live = trogonai_harness_render::transcript_runtime::format_historical_tool_status_line(
        Styles::default(),
        ToolOutcomeKind::Cancelled,
        b"Cancelled sleep 30",
    );
    let saved = trogonai_harness_render::resume_projection::format_historical_tool_status_line(
        ToolOutcomeKind::Cancelled,
        "Cancelled sleep 30",
    );
    for output in [
        question,
        String::from_utf8(live).unwrap(),
        String::from_utf8(saved).unwrap(),
    ] {
        assert!(output.contains("▪"), "{output:?}");
        assert!(!output.contains("■"), "{output:?}");
    }
}

#[test]
fn model_facts_distinguish_intrinsic_speed_from_optional_fast_mode() {
    for (id, optional, expected) in [
        ("test/regular", true, "Fast mode"),
        ("test/model-fast", false, "Fast"),
        ("test/model-fast", true, "Fast · Fast mode"),
        ("test/regular", false, ""),
    ] {
        let metadata = GatewayMetadata {
            features: ModelFeatures {
                fast_mode: optional,
                ..ModelFeatures::default()
            },
            ..GatewayMetadata::default()
        };
        let items = [ModelMenuItem {
            id: ModelId::new(id).unwrap(),
            capabilities: Capabilities::resolve(id, Some(&metadata)),
        }];
        for width in [38, 80] {
            let projection = model_menu_projection(ModelMenuSource {
                active: true,
                load_state: ModelMenuLoadState::Ready,
                items: &items,
                ..ModelMenuSource::default()
            });
            let count = menu_row_count(projection, 20);
            let rows = (0..count)
                .map(|row| compose_model_menu_row(&RenderTheme::default(), projection, row, width, count))
                .collect::<Vec<_>>();
            let row = rows.iter().find(|row| row.contains(id)).unwrap();
            if expected.is_empty() {
                assert!(!row.contains("Fast"), "{row:?}");
            } else {
                assert!(row.contains(expected), "{row:?}");
            }
            if !optional {
                assert!(!row.contains("Fast mode"), "{row:?}");
            }
            assert!(
                trogonai_harness_text::width::visible_width_ignoring_ansi(row) <= usize::from(width),
                "{row:?}"
            );
        }
    }
}

#[test]
fn old_and_compact_cancelled_statuses_keep_the_same_group_child_and_footer_label() {
    for marker in ["■", "▪"] {
        let text = format!("\x1b[33m{marker}\x1b[0m Cancelled sleep 30 · What can trogonai do differently?");
        let entries = [TranscriptEntry::RawBytes {
            id: 1,
            created_at_ms: 0,
            inline_hidden: false,
            bytes: text.as_bytes().to_vec(),
            class: RawEntryClass::ToolStatus,
            lifecycle_pinned: false,
        }];
        let details = [ToolDetailRecord {
            entry_id: 1,
            created_at_ms: 0,
            tool_name: "run_command".to_owned(),
            captured_command: false,
            activity_kind: Some(ToolActivityKind::Command),
            arguments_json: None,
            result: None,
            result_handle: None,
            command_artifact_handle: None,
            command_output_replay: None,
            command_process_presentation: None,
            command_display: None,
            command_action_label: None,
            outcome: Some(ToolOutcomeKind::Cancelled),
            fallback_disposition: None,
            lifecycle_id: None,
            presentation_group_id: None,
            command_output_entry_id: None,
        }];
        let compact =
            tool_group_projection::build_styled(&entries, &details, 80, SummaryStyle::default(), Styles::default());
        let full = tool_group_projection::build_expanded_styled_interruptible::<fn() -> bool>(
            &entries,
            &details,
            80,
            SummaryStyle::default(),
            Styles::default(),
            None,
        )
        .unwrap();
        for projection in [compact, full] {
            let ProjectionAction::Override { bytes, .. } = &projection.entry_actions[0] else {
                panic!("cancelled tool must remain grouped");
            };
            let output = String::from_utf8(bytes.clone()).unwrap();
            assert!(output.contains("1 cancelled"), "{output:?}");
            let child = output.lines().find(|line| line.starts_with('└')).unwrap();
            assert!(child.contains("Cancelled"), "{child:?}");
            assert!(!child.contains(marker), "{child:?}");
            assert!(!child.contains("What can"), "{child:?}");
        }
        assert!(matches!(&entries[0], TranscriptEntry::RawBytes { bytes, .. } if bytes == text.as_bytes()));
        let projection = ActivityProjection::ToolSlot {
            entry: trogonai_harness_output::EntryId::new(1),
            fallback_label: text,
            active: false,
            kind: ToolActivityKind::Command,
            thinking_label: Some("Thinking".to_owned()),
        };
        let mut footer = Vec::new();
        trogonai_harness_render::footer_render_input::append_activity_tool_label(&mut footer, &projection, 80);
        let footer = String::from_utf8(footer).unwrap();
        assert!(footer.contains("└ Cancelled sleep 30"), "{footer:?}");
        assert!(!footer.contains(marker), "{footer:?}");
    }
}

#[test]
fn ultra_mode_requires_an_explicit_catalog_capability() {
    for (capability, expected) in [
        (PremiumLatencyCapability::Unknown, false),
        (PremiumLatencyCapability::Unsupported, false),
        (PremiumLatencyCapability::Ultrafast, true),
    ] {
        let metadata = GatewayMetadata {
            features: ModelFeatures {
                premium_latency: capability,
                ..ModelFeatures::default()
            },
            ..GatewayMetadata::default()
        };
        let items = [ModelMenuItem {
            id: ModelId::new("openai/gpt-6.1-sol").unwrap(),
            capabilities: Capabilities::resolve("openai/gpt-6.1-sol", Some(&metadata)),
        }];
        let projection = model_menu_projection(ModelMenuSource {
            active: true,
            load_state: ModelMenuLoadState::Ready,
            items: &items,
            ..ModelMenuSource::default()
        });
        let count = menu_row_count(projection, 20);
        let rows = (0..count)
            .map(|row| compose_model_menu_row(&RenderTheme::default(), projection, row, 80, count))
            .collect::<Vec<_>>();
        let row = rows.iter().find(|row| row.contains("openai/gpt-6.1-sol")).unwrap();
        assert_eq!(row.contains("Ultra mode"), expected, "{row:?}");
    }
}

#[test]
fn mixed_model_fact_columns_stay_aligned_at_narrow_and_wide_widths() {
    let metadata = GatewayMetadata {
        features: ModelFeatures {
            fast_mode: true,
            ..ModelFeatures::default()
        },
        ..GatewayMetadata::default()
    };
    let items = [
        ModelMenuItem {
            id: ModelId::new("test/regular").unwrap(),
            capabilities: Capabilities::resolve("test/regular", Some(&metadata)),
        },
        ModelMenuItem {
            id: ModelId::new("test/always-fast").unwrap(),
            capabilities: Capabilities::for_model("test/always-fast"),
        },
        ModelMenuItem {
            id: ModelId::new("test/both-fast").unwrap(),
            capabilities: Capabilities::resolve("test/both-fast", Some(&metadata)),
        },
    ];
    for width in [38, 80] {
        let projection = model_menu_projection(ModelMenuSource {
            active: true,
            load_state: ModelMenuLoadState::Ready,
            items: &items,
            ..ModelMenuSource::default()
        });
        let count = menu_row_count(projection, 20);
        let rows = (0..count)
            .map(|row| compose_model_menu_row(&RenderTheme::default(), projection, row, width, count))
            .collect::<Vec<_>>();
        let columns = items
            .iter()
            .map(|item| {
                let row = rows.iter().find(|row| row.contains(item.id.as_str())).unwrap();
                let start = row.find("Fast").unwrap();
                assert!(trogonai_harness_text::width::visible_width_ignoring_ansi(row) <= usize::from(width));
                trogonai_harness_text::width::visible_width_ignoring_ansi(&row[..start])
            })
            .collect::<Vec<_>>();
        assert!(columns.windows(2).all(|pair| pair[0] == pair[1]), "{rows:?}");
    }
}
