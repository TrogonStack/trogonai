#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Agent styles, composed in code.
//!
//! A [`Style`] names everything that makes an agent behave one particular
//! way: its prompt, its tools, how much output they keep, where workspace
//! guidance goes, what happens to history, how many steps it may take and
//! what runs around each model call. [`compose`] turns a style into the launch
//! the harness runs, and [`StyleSession`] runs one session as the style says.
//!
//! The pieces styles share stand alone too: a blocking [`BashTool`], the
//! [`ReadTool`], [`EditTool`] and [`WriteTool`] that work on files inside the
//! workspace, [`apply_edits`] for a batch of replacements against one snapshot,
//! the [`OutputShape`] that trims what a command printed, the instruction loader
//! that finds a workspace's guidance file, the [`Meter`] that writes one line
//! per model call and the [`TranscriptFile`] that lets the model edit its own
//! conversation. None of them reads settings, environment variables or flags;
//! a style states its choices in code.

mod bash_tool;
mod duration_text;
mod edit_tool;
mod file_tool;
mod instructions;
mod meter;
pub mod model_call_plugin;
mod opening;
mod output_shape;
mod prompt_command;
mod read_tool;
mod session_files;
mod style;
mod style_session;
mod transcript_file;
mod wording;
mod write_tool;

pub use bash_tool::{BASH_TOOL_NAME, BashPresentation, BashTool, DEFAULT_TIMEOUT_S, MAX_TIMEOUT_S};
pub use edit_tool::{EDIT_TOOL_NAME, EditPresentation, EditReplacement, EditTool, apply_edits};
pub use instructions::{
    DiscoveredInstruction, FREEHAND_INSTRUCTION_FILES, InstructionDiscovery, InstructionGrant, InstructionOrigin,
    InstructionTrust, InstructionWalk, Instructions, InstructionsError, append_discovered_to_system_prompt,
    discover_instructions, load_instructions, prepend_discovered,
};
pub use meter::{Meter, MeterLine};
pub use model_call_plugin::ModelCallPlugin;
pub use opening::{
    FirstUserRenderer, ListedSkill, Opening, OpeningContext, OpeningDocs, OpeningError, OpeningFacts, OpeningHost,
    OpeningKind, OpeningModel, SkillCollision, SkillRoot, SystemRenderer, compose_opening,
};
pub use output_shape::{FREEHAND_MAX_CHARS, OutputShape, PI_MAX_BYTES, PI_MAX_LINES};
pub use prompt_command::PromptCommand;
pub use read_tool::{READ_TOOL_NAME, ReadPresentation, ReadTool};
pub use session_files::SessionFiles;
pub use style::{
    CallHookFactory, ComposeError, ComposeInputs, InstructionPlacement, RAISED_TOOL_RESULT_BYTES, Style, compose,
    compose_with_model_call_plugin, compose_with_tools, named_reasoning,
};
pub use style_session::{Reply, StyleSession, StyleSessionError};
pub use transcript_file::TranscriptFile;
pub use trogonai_harness_types::{ReasoningEffort, SessionId};
pub use wording::ToolWording;
pub use write_tool::{WRITE_TOOL_NAME, WritePresentation, WriteTool};
