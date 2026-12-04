use std::path::PathBuf;

use trogonai_harness_commands::SLASH_REGISTRY;
use trogonai_harness_host::Tracer;
use trogonai_harness_input::{PasteId, PastedBlock, SkillToken};
use trogonai_harness_permissions::{ApprovalPrompt, PermissionRequest};
use trogonai_harness_types::{ImageAttachment, ImageId, ImageToken, Span};

use super::*;
use crate::footer_surface_frame::{FooterFramePaintTrace, SurfaceFooterShell};
use crate::footer_viewport::FooterViewport;
use crate::question_ui::{QuestionPanelEntry, QuestionPanelOption, question_panel_rows_for_layout};

fn test_shell<'a>(
    runtime: &'a mut TranscriptRuntime,
    viewport: &'a mut FooterViewport,
    trace: &'a mut FooterFramePaintTrace,
) -> SurfaceFooterShell<'a> {
    runtime.layout = Layout::from_size(20, 48, 4).expect("test layout");
    runtime.store.cursor_row = 12;
    runtime.store.cursor_col = 1;
    SurfaceFooterShell {
        runtime,
        footer_viewport: viewport,
        footer_trace: trace,
    }
}

fn composed_row(frame: &ComposedFooterFrame, row: u16) -> String {
    String::from_utf8_lossy(
        &frame
            .rows
            .iter()
            .find(|composed| composed.row == row)
            .expect("composed row")
            .text,
    )
    .into_owned()
}

#[test]
fn minimal_maxxing_suppresses_composer_chrome_regardless_of_appearance() {
    assert_eq!(
        composer_top_chrome_rows(true, InputAppearance::Lines, MaxxingMode::Minimal),
        0
    );
    assert_eq!(
        composer_top_chrome_rows(true, InputAppearance::Tint, MaxxingMode::Minimal),
        0
    );
}

#[test]
fn visible_input_rows_preserve_paste_image_skill_and_selection_entities() {
    let text = "[Pasted text #7, 1 line] [Image #9] $review";
    let paste_end = "[Pasted text #7, 1 line]".len();
    let image_start = paste_end + 1;
    let image_end = image_start + "[Image #9]".len();
    let skill_start = image_end + 1;
    let paste = [PastedBlock::new(
        PasteId::new(7),
        "pasted contents",
        Span::new(0, paste_end).expect("paste span"),
    )];
    let image_tokens = [ImageToken {
        span: Span::new(image_start, image_end).expect("image span"),
        id: ImageId::new(9),
    }];
    let skill_tokens = [SkillToken::new(
        Span::new(skill_start, text.len()).expect("skill span"),
        "review",
        PathBuf::from("/tmp/review/SKILL.md"),
        None,
    )];
    let images = [ImageAttachment {
        id: 9,
        path: "diagram.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }];
    let entities = ComposerEntities {
        pasted_blocks: &paste,
        image_tokens: &image_tokens,
        skill_tokens: &skill_tokens,
        selection: Span::new(skill_start, text.len()),
    };
    let ctx = crate::footer_render_input::RenderContext {
        pending_images: &images,
        input_entities: entities,
        ..crate::footer_render_input::RenderContext::default()
    };
    let mut runtime = TranscriptRuntime::default();
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let shell = test_shell(&mut runtime, &mut viewport, &mut trace);
    let source = composer_source(text, text.len(), shell.layout().cols(), &images, entities);
    let summary = visual_layout::summarize(source, None);
    let mut input = FooterPlannerInput::default(&ctx);
    input.input_display = text;
    input.input_cursor = text.len();
    input.input_summary = summary;
    input.input_window = visual_layout::visible_window(summary.cursor.row_index, summary.total_rows, 4);
    input.input_extra = u16::try_from(summary.total_rows.saturating_sub(1)).unwrap_or(u16::MAX);
    input.footer_extra_rows = Some(input.input_extra);
    let plan = plan_footer_paint(&shell, &input).paint;

    let frame = compose_footer_frame(&shell, &input, plan).expect("compose entity input");
    let text = frame
        .rows
        .iter()
        .map(|row| String::from_utf8_lossy(&row.text))
        .collect::<String>();

    assert!(text.contains("[Pasted text #7, 1 line]"));
    assert!(text.contains("diagram.png"));
    assert!(text.contains("\x1b[7m"));
    assert!(text.contains("review"));
    assert!(!text.contains("$review"));
}

#[test]
fn queued_editor_uses_its_entities_and_blanks_the_live_composer() {
    let queued_text = "$review";
    let skill_tokens = [SkillToken::new(
        Span::new(0, queued_text.len()).expect("skill span"),
        "review",
        PathBuf::from("/tmp/review/SKILL.md"),
        None,
    )];
    let queued_entities = ComposerEntities {
        skill_tokens: &skill_tokens,
        selection: Span::new(0, queued_text.len()),
        ..ComposerEntities::default()
    };
    let cards = [crate::footer_render_input::QueuedPromptCard {
        bytes: String::new(),
        row_count: 1,
        editing: true,
    }];
    let ctx = crate::footer_render_input::RenderContext {
        queued_count: 1,
        queued_paused: true,
        queued_prompt_cards: &cards,
        queued_prompt_card_rows: 1,
        queued_editor: Some(crate::footer_render_input::QueuedEditor {
            bytes: queued_text,
            cursor: queued_text.len(),
            entities: queued_entities,
        }),
        input_entities: ComposerEntities {
            selection: Span::new(0, "live composer".len()),
            ..ComposerEntities::default()
        },
        ..crate::footer_render_input::RenderContext::default()
    };
    let mut runtime = TranscriptRuntime::default();
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let shell = test_shell(&mut runtime, &mut viewport, &mut trace);
    let mut input = FooterPlannerInput::default(&ctx);
    input.input_display = "live composer";
    input.input_cursor = input.input_display.len();
    input.banner_active = true;
    // One card row, the paused hint, and the two blank rows framing the card.
    input.banner_rows = 4;
    input.footer_extra_rows = Some(input.banner_rows);
    let plan = plan_footer_paint(&shell, &input).paint;

    let frame = compose_footer_frame(&shell, &input, plan).expect("compose queued editor");
    let queued = composed_row(&frame, plan.footer.banner);
    let live = composed_row(&frame, plan.footer.input_base);

    assert!(queued.contains("\x1b[7m"));
    assert!(queued.contains("review"));
    assert!(!queued.contains("$review"));
    assert!(!live.contains("live composer"));
    assert!(composed_row(&frame, plan.footer.banner + 1).is_empty());
    assert!(composed_row(&frame, plan.footer.banner + 2).contains("paused · enter to send"));
    assert!(composed_row(&frame, plan.footer.banner + 3).is_empty());
    assert_eq!(frame.cursor.row, plan.footer.banner);
    assert_eq!(frame.cursor.col, 9);
}

#[test]
fn slash_menu_category_projection_reaches_composed_rows() {
    let ctx = crate::footer_render_input::RenderContext {
        slash_registry: SLASH_REGISTRY,
        slash_menu_categories: true,
        ..crate::footer_render_input::RenderContext::default()
    };
    let mut runtime = TranscriptRuntime::default();
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let shell = test_shell(&mut runtime, &mut viewport, &mut trace);
    shell.runtime.layout = Layout::from_size(20, 100, 4).expect("wide layout");
    let slash_layout = crate::picker_presentation::slash_menu_layout(
        SLASH_REGISTRY,
        "/mo",
        &[],
        0,
        0,
        crate::picker_presentation::PickerSpace {
            terminal_rows: 20,
            input_extra: 0,
            banner_rows: 0,
        },
    )
    .expect("model slash layout");
    let mut input = FooterPlannerInput::default(&ctx);
    input.input_display = "/mo";
    input.input_cursor = 3;
    input.show_picker = true;
    input.picker_kind = PickerKind::Slash;
    input.picker_rows = slash_layout.row_count;
    input.slash_menu_layout = Some(slash_layout);
    input.footer_extra_rows = Some(slash_layout.row_count);
    let plan = plan_footer_paint(&shell, &input).paint;

    let frame = compose_footer_frame(&shell, &input, plan).expect("compose slash menu");
    let text = frame
        .rows
        .iter()
        .map(|row| String::from_utf8_lossy(&row.text))
        .collect::<String>();

    assert!(text.contains("/model"));
    assert!(text.contains("Model"));
}

#[test]
fn approval_guard_precedes_question_menu_and_picker_guards_while_queue_remains_visible() {
    let options = [QuestionPanelOption {
        label: "question fallback",
        description: None,
        is_freeform: false,
    }];
    let question = crate::footer_render_input::QuestionProjection {
        current_entry: Some(QuestionPanelEntry {
            question: "question fallback?",
            options: &options,
            choice_index: 0,
            freeform_buffer: "",
            freeform_cursor: 0,
        }),
        current_index: 0,
        entry_count: 1,
    };
    let mut prompt = ApprovalPrompt::new();
    assert!(
        prompt.sync_request(
            &Tracer::disabled(),
            Some(
                PermissionRequest::new(1, "shell.run approval-wins")
                    .expect("approval request")
                    .about_a_command("approval-wins")
            )
        )
    );
    let ctx = crate::footer_render_input::RenderContext {
        queued_count: 1,
        question: Some(question),
        appearance_menu: crate::footer_render_input::AppearanceMenuProjection {
            active: true,
            ..crate::footer_render_input::AppearanceMenuProjection::default()
        },
        statusline_menu: crate::footer_render_input::StatuslineMenuProjection {
            active: true,
            ..crate::footer_render_input::StatuslineMenuProjection::default()
        },
        ..crate::footer_render_input::RenderContext::default()
    };
    let mut runtime = TranscriptRuntime::default();
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let shell = test_shell(&mut runtime, &mut viewport, &mut trace);
    let mut input = FooterPlannerInput::default(&ctx);
    input.approval = prompt.projection();
    input.show_picker = true;
    input.picker_items = &["picker fallback"];
    input.picker_rows = 8;
    input.banner_active = true;
    // The collapsed queue banner row and the gap below it.
    input.banner_rows = 2;
    input.footer_extra_rows = Some(input.picker_rows.saturating_add(input.banner_rows));
    let plan = plan_footer_paint(&shell, &input).paint;

    let frame = compose_footer_frame(&shell, &input, plan).expect("compose approval");
    let text = frame
        .rows
        .iter()
        .map(|row| String::from_utf8_lossy(&row.text))
        .collect::<String>();

    assert!(text.contains("Would you like to run the following command?"));
    assert!(text.contains("1 queued message"));
    assert!(!text.contains("question fallback"));
    assert!(!text.contains("Appearance"));
    assert!(!text.contains("Status line"));
    assert!(!text.contains("picker fallback"));
}

#[test]
fn generic_picker_composition_emits_selected_and_unselected_rows() {
    let mut runtime = TranscriptRuntime::default();
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let shell = test_shell(&mut runtime, &mut viewport, &mut trace);
    let ctx = crate::footer_render_input::RenderContext::default();
    let items = ["alpha", "beta"];
    let mut input = FooterPlannerInput::default(&ctx);
    input.input_visible = false;
    input.show_picker = true;
    input.picker_rows = 2;
    input.picker_items = &items;
    input.picker_selection_index = 1;
    let plan = plan_footer_paint(&shell, &input).paint;

    let frame = compose_footer_frame(&shell, &input, plan).expect("compose footer");
    let text = frame
        .rows
        .iter()
        .flat_map(|row| row.text.iter().copied())
        .collect::<Vec<_>>();
    let text = String::from_utf8(text).expect("footer is utf-8");
    assert!(text.contains("alpha"));
    assert!(text.contains("beta"));
    assert!(!frame.cursor_visible);
}

#[test]
fn caller_theme_reaches_picker_rows() {
    let mut runtime = TranscriptRuntime::default();
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let shell = test_shell(&mut runtime, &mut viewport, &mut trace);
    let ctx = crate::footer_render_input::RenderContext::default();
    let items = ["alpha", "beta"];
    let mut input = FooterPlannerInput::default(&ctx);
    input.input_visible = false;
    input.show_picker = true;
    input.picker_rows = 2;
    input.picker_items = &items;
    input.picker_selection_index = 1;
    let plan = plan_footer_paint(&shell, &input).paint;
    let mut theme = RenderTheme::default();
    theme.theme.selected_completion_style = "<live-selected>".into();

    let frame = compose_footer_frame_with_theme(&shell, &input, plan, &theme).expect("compose themed footer");
    let text = frame
        .rows
        .iter()
        .map(|row| String::from_utf8_lossy(&row.text))
        .collect::<String>();

    assert!(text.contains("<live-selected>beta"));
}

#[test]
fn transcript_viewer_uses_live_theme_and_minimal_rail() {
    let mut runtime = TranscriptRuntime::default();
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let shell = test_shell(&mut runtime, &mut viewport, &mut trace);
    let ctx = crate::footer_render_input::RenderContext {
        transcript_depth: trogonai_harness_output::Depth::Full,
        ..crate::footer_render_input::RenderContext::default()
    };
    let mut input = FooterPlannerInput::default(&ctx);
    input.input_visible = false;
    let plan = plan_footer_paint(&shell, &input).paint;
    let mut theme = RenderTheme::default();
    theme.theme.statusline_style = "<live-status>".into();

    let frame = compose_footer_frame_with_theme(&shell, &input, plan, &theme).expect("compose transcript viewer");
    let navigation = frame
        .rows
        .iter()
        .find(|row| row.row == plan.footer.top_divider)
        .expect("navigation row");
    let navigation = String::from_utf8_lossy(&navigation.text);

    assert!(navigation.contains("┃\u{1b}[0m <live-status>full detail"));
}

#[test]
fn appearance_guard_precedes_compact_command_menu_guard() {
    let mut runtime = TranscriptRuntime::default();
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let shell = test_shell(&mut runtime, &mut viewport, &mut trace);
    let mut ctx = crate::footer_render_input::RenderContext::default();
    ctx.appearance_menu.active = true;
    ctx.statusline_menu.active = true;
    let mut input = FooterPlannerInput::default(&ctx);
    input.input_visible = false;
    input.picker_rows = crate::footer_appearance_menu::ROW_COUNT;
    let plan = plan_footer_paint(&shell, &input).paint;

    let frame = compose_footer_frame(&shell, &input, plan).expect("compose footer");
    let text = frame
        .rows
        .iter()
        .map(|row| String::from_utf8_lossy(&row.text))
        .collect::<String>();
    assert!(!text.contains("Status line"));
}

#[test]
fn question_panel_rows_delegate_freeform_cursor_and_padding() {
    let freeform_buffer = "cargo check and cargo test";
    let options = [
        QuestionPanelOption {
            label: "Run checks",
            description: Some("before pushing"),
            is_freeform: false,
        },
        QuestionPanelOption {
            label: "Other",
            description: None,
            is_freeform: true,
        },
    ];
    let question = crate::footer_render_input::QuestionProjection {
        current_entry: Some(QuestionPanelEntry {
            question: "Which verification path should run?",
            options: &options,
            choice_index: 1,
            freeform_buffer,
            freeform_cursor: freeform_buffer.len(),
        }),
        current_index: 0,
        entry_count: 1,
    };
    let width = 48;
    let panel_rows = question_panel_rows_for_layout(
        QuestionPanel {
            current: question.current_entry,
        },
        width,
    );
    let mut runtime = TranscriptRuntime::default();
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let shell = test_shell(&mut runtime, &mut viewport, &mut trace);
    let mut ctx = crate::footer_render_input::RenderContext {
        question: Some(question),
        ..crate::footer_render_input::RenderContext::default()
    };
    ctx.appearance_menu.active = true;
    ctx.statusline_menu.active = true;
    let mut input = FooterPlannerInput::default(&ctx);
    input.input_visible = false;
    input.show_picker = true;
    input.picker_items = &["picker fallback"];
    input.picker_rows = panel_rows.saturating_add(1);
    input.footer_extra_rows = Some(input.picker_rows);
    let plan = plan_footer_paint(&shell, &input).paint;

    let frame = compose_footer_frame(&shell, &input, plan).expect("compose question footer");
    let frame_text = frame
        .rows
        .iter()
        .map(|row| String::from_utf8_lossy(&row.text))
        .collect::<String>();
    let panel = frame
        .rows
        .iter()
        .filter(|row| {
            row.row >= plan.footer.picker_start && row.row < plan.footer.picker_start.saturating_add(input.picker_rows)
        })
        .map(|row| String::from_utf8_lossy(&row.text))
        .collect::<Vec<_>>();
    let text = panel.iter().map(AsRef::as_ref).collect::<String>();

    assert_eq!(panel.len(), usize::from(input.picker_rows));
    assert!(text.contains("Which verification"));
    assert!(text.contains("cargo check"));
    assert!(text.contains("\x1b[7m"));
    assert!(frame_text.contains("enter answer"));
    assert_eq!(panel.last().expect("padding row").as_ref(), "\x1b[0m");
}

#[test]
fn question_guard_precedes_appearance_compact_menu_and_picker_guards() {
    let options = [QuestionPanelOption {
        label: "Question option",
        description: None,
        is_freeform: false,
    }];
    let question = crate::footer_render_input::QuestionProjection {
        current_entry: Some(QuestionPanelEntry {
            question: "Question owns this band?",
            options: &options,
            choice_index: 0,
            freeform_buffer: "",
            freeform_cursor: 0,
        }),
        current_index: 0,
        entry_count: 1,
    };
    let mut runtime = TranscriptRuntime::default();
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let shell = test_shell(&mut runtime, &mut viewport, &mut trace);
    let mut ctx = crate::footer_render_input::RenderContext {
        question: Some(question),
        ..crate::footer_render_input::RenderContext::default()
    };
    ctx.appearance_menu.active = true;
    ctx.statusline_menu.active = true;
    let mut input = FooterPlannerInput::default(&ctx);
    input.input_visible = false;
    input.show_picker = true;
    input.picker_items = &["picker fallback"];
    input.picker_rows = question_panel_rows_for_layout(
        QuestionPanel {
            current: question.current_entry,
        },
        shell.layout().cols(),
    );
    input.footer_extra_rows = Some(input.picker_rows);
    let plan = plan_footer_paint(&shell, &input).paint;

    let frame = compose_footer_frame(&shell, &input, plan).expect("compose question footer");
    let text = frame
        .rows
        .iter()
        .map(|row| String::from_utf8_lossy(&row.text))
        .collect::<String>();

    assert!(text.contains("Question owns this band?"));
    assert!(text.contains("Question option"));
    assert!(text.contains("enter answer"));
    assert!(!text.contains("Appearance"));
    assert!(!text.contains("Status line"));
    assert!(!text.contains("picker fallback"));
}

#[test]
fn statusline_menu_keeps_the_main_status_hint() {
    let mut runtime = TranscriptRuntime::default();
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let shell = test_shell(&mut runtime, &mut viewport, &mut trace);
    let ctx = crate::footer_render_input::RenderContext {
        has_api_key: true,
        model: "statusline-hint-model",
        statusline_menu: crate::footer_render_input::StatuslineMenuProjection {
            active: true,
            ..crate::footer_render_input::StatuslineMenuProjection::default()
        },
        ..crate::footer_render_input::RenderContext::default()
    };
    let mut input = FooterPlannerInput::default(&ctx);
    input.input_visible = false;
    input.picker_rows = 1;
    input.footer_extra_rows = Some(1);
    let plan = plan_footer_paint(&shell, &input).paint;

    let frame = compose_footer_frame(&shell, &input, plan).expect("compose statusline menu");
    let hint = frame
        .rows
        .iter()
        .find(|row| row.row == plan.footer.hint)
        .expect("hint row");
    let hint = String::from_utf8_lossy(&hint.text);

    assert!(hint.contains("statusline-hint-model"));
}
