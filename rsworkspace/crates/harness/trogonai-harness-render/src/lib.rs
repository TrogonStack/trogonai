#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Rendering terminal frames from trogonai presentation state.
//!
//! The renderer owns layout, drawing policy, and pure terminal protocol
//! primitives. Terminal access remains behind [`trogonai_harness_host`] capabilities.

#![forbid(unsafe_code)]

pub mod activity_overlay;
pub mod activity_placement;
pub mod assistant_wrap;
pub mod build_checkpoint;
pub mod code_highlight;
pub mod code_highlight_languages;
pub mod color;
mod color_policy;
pub mod command_output_runtime;
pub mod facade;
pub mod footer_appearance_menu;
pub mod footer_approval_readiness;
pub mod footer_approval_ui;
pub mod footer_compact_command_menu;
pub mod footer_help_menu;
pub mod footer_info_panel;
pub mod footer_layout;
pub mod footer_model_menu;
pub mod footer_presentation;
pub mod footer_render_input;
pub mod footer_resume_menu;
pub mod footer_settings_menu;
pub mod footer_skills_menu;
pub mod footer_surface_frame;
pub mod footer_usage;
pub mod footer_viewport;
pub mod frame_builder;
pub mod frame_cell_match;
pub mod frame_fixed_point;
pub mod frame_layout;
pub mod frame_retention;
pub mod frame_scroll_plan;
pub mod frame_surface;
pub mod frame_types;
pub mod full_transcript_page;
pub mod full_transcript_screen;
pub mod full_transcript_view;
pub mod full_transcript_worker;
pub mod input_presentation;
pub mod interaction_state;
pub mod paint_plan;
pub mod picker_presentation;
pub mod question_freeform_layout;
pub mod question_ui;
pub mod render_request;
pub mod resume_projection;
pub mod retention_rebase;
pub mod retired_settings;
pub mod rewrite_publication;
pub mod row_text;
pub mod sgr_state;
pub mod shimmer_runtime;
pub mod source_preparation;
pub mod terminal;
pub mod terminal_diff;
pub mod theme_detection;
pub mod theme_loader;
pub mod theme_protocol;
pub mod tool_group_projection;
pub mod transcript_blocks;
pub mod transcript_entry_log;
pub mod transcript_io;
pub mod transcript_measure;
pub mod transcript_painter;
pub mod transcript_publication_rebase;
pub mod transcript_runtime;
pub mod transcript_store;
mod transcript_table;
pub mod transcript_writer;
pub mod ui_observer;
pub mod user_message_card;
pub mod viewport_runtime;
pub mod viewport_selection;
pub mod visual_layout;
mod widen;
