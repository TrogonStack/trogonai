#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Pi: an agent with four tools, a short prompt, and history summarized only
//! when the window is nearly full.
//!
//! Pi offers file operations and Bash, with guidance and skills in the
//! system prompt. When reported input passes the window less
//! [`PI_SUMMARY_RESERVE`], the session can summarize older turns or
//! completed steps. An eligible overflow can also trigger a single retry.
//!
//! [`pi`] states the style. Native builds also provide launchers for
//! the person's existing profile, provider and model.

mod constants;
#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(test)]
mod tests;
mod wording;

use std::sync::Arc;

use trogonai_harness_agent::builtin_prompt::{AgentDefinition, DefinitionPart};
use trogonai_harness_agent::runtime_config::ResponsesSummary;
use trogonai_harness_agent::runtime_config::{HistoryStrategy, StepPacing};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::provider::{ResponsesCacheFormat, ResponsesPresentation};
use trogonai_harness_contracts::{PermissionMode, Tool};
use trogonai_harness_style::{
    BashPresentation, BashTool, EditPresentation, EditTool, InstructionDiscovery, InstructionOrigin,
    InstructionPlacement, InstructionWalk, Opening, OpeningFacts, OpeningKind, OutputShape, ReadPresentation, ReadTool,
    SessionFiles, SkillCollision, SkillRoot, Style, ToolWording, WritePresentation, WriteTool, named_reasoning,
};

pub use constants::{
    PI_INSTRUCTION_FILES, PI_KEEP_RECENT, PI_REASONING, PI_SUMMARY_RESERVE, PI_SYSTEM_PROMPT, STYLE_NAME,
};
#[cfg(not(target_arch = "wasm32"))]
pub use native::{Launch, PiError, launch, launch_with_bash, launch_with_tools, open, open_with_host, reopen, run};

/// Pi guidance with workspace-only access until the host supplies trust,
/// any additional grants and the optional agent directory.
#[must_use]
pub fn pi_instructions(workspace: &std::path::Path) -> InstructionDiscovery<'_> {
    InstructionDiscovery {
        walk: InstructionWalk::AncestorsFromCwd,
        cwd: Some(workspace),
        strip_bom: true,
        ..InstructionDiscovery::workspace_root(workspace, &PI_INSTRUCTION_FILES)
    }
}

/// Workspace skill directories Pi can list with the workspace grant.
#[must_use]
pub fn pi_skill_roots(workspace: &std::path::Path) -> Vec<SkillRoot> {
    vec![SkillRoot {
        directory: workspace.join(".pi").join("skills"),
        origin: InstructionOrigin::Project,
    }]
}

/// Replacement prompt files Pi looks for in the workspace.
#[must_use]
pub fn pi_replace_candidates(workspace: &std::path::Path) -> Vec<std::path::PathBuf> {
    vec![workspace.join(".pi").join("SYSTEM.md")]
}

/// Appended prompt files Pi looks for in the workspace.
#[must_use]
pub fn pi_append_candidates(workspace: &std::path::Path) -> Vec<std::path::PathBuf> {
    vec![workspace.join(".pi").join("APPEND_SYSTEM.md")]
}

/// System-section opening Pi composes from the workspace and host cwd.
///
/// The agent directory, docs paths and model identity stay unset until the
/// host supplies them. The binary does not read process environment variables.
#[must_use]
pub fn pi_opening<'a>(
    workspace: &'a std::path::Path,
    skill_roots: &'a [SkillRoot],
    replace_candidates: &'a [std::path::PathBuf],
    append_candidates: &'a [std::path::PathBuf],
) -> Opening<'a> {
    Opening {
        kind: OpeningKind::RenderedSystem(wording::system_prompt),
        collision: SkillCollision::FirstWins,
        max_instruction_chars: None,
        facts: OpeningFacts {
            cwd: workspace,
            date: None,
            os: None,
            arch: None,
            shell: None,
            git_root: None,
            model: None,
            tools: &["read", "bash", "edit", "write"],
            docs: None,
            integrations: &[],
            include_environment: false,
        },
        skill_roots,
        replace_candidates,
        append_candidates,
    }
}

/// The Pi style.
#[must_use]
pub fn pi() -> Style {
    Style {
        name: STYLE_NAME,
        definition,
        tools: four_tools,
        output: OutputShape::pi(),
        instruction_files: &PI_INSTRUCTION_FILES,
        instruction_placement: InstructionPlacement::InSystemPrompt,
        history: HistoryStrategy::Summarize {
            reserve: PI_SUMMARY_RESERVE,
            keep_recent: crate::constants::PI_KEEP_RECENT,
        },
        pacing: StepPacing::Silent,
        turn_policy: trogonai_harness_agent::runtime_config::TurnPolicy {
            responses: ResponsesPresentation {
                omit_tool_strict: true,
                implicit_auto_choice: true,
                session_cache: Some(ResponsesCacheFormat::Hyphenated),
                replay_item_ids: true,
                ..Default::default()
            },
            responses_summary: Some(ResponsesSummary {
                prompt: Some(&constants::SUMMARY),
                active_prompt: Some(&constants::ACTIVE_SUMMARY),
                ceiling: None,
                share_cache: false,
            }),
            tool_errors: trogonai_harness_contracts::provider::ToolErrorPresentation::Verbatim,
            ..Default::default()
        },
        steps: MaxAgentSteps::Unbounded,
        effort: named_reasoning(PI_REASONING),
        permission: PermissionMode::Yolo,
        notes_review: false,
        call_hook: None,
        title_call: false,
    }
}

/// The definition Pi's system prompt is built from: its identity and nothing else.
///
/// Pi keeps no files of its own beside the session, so where the session
/// keeps them does not change the prompt.
fn definition(_paths: &SessionFiles) -> AgentDefinition {
    AgentDefinition::empty().with_part(DefinitionPart::Identity, PI_SYSTEM_PROMPT.to_owned())
}

/// `read`, `bash`, `edit` and `write`, in the order the model is offered them.
fn four_tools(shape: OutputShape) -> Vec<Arc<dyn Tool>> {
    tools_with_bash(shape, std::convert::identity)
}

/// Use the stock tool descriptions and configure only the command binding.
#[must_use]
pub fn tools_with_bash(shape: OutputShape, configure: impl FnOnce(BashTool) -> BashTool) -> Vec<Arc<dyn Tool>> {
    configured_tools(
        shape,
        wording::read(),
        wording::bash(),
        wording::edit(),
        wording::write(),
        configure,
    )
}

/// Compose the same ordered tools with caller-supplied descriptions.
/// Input checking, approval, execution and output shaping stay with each tool.
#[must_use]
pub fn tools_with_wording(
    shape: OutputShape,
    read: ToolWording<'_>,
    bash: ToolWording<'_>,
    edit: ToolWording<'_>,
    write: ToolWording<'_>,
) -> Vec<Arc<dyn Tool>> {
    configured_tools(shape, read, bash, edit, write, std::convert::identity)
}

fn configured_tools(
    shape: OutputShape,
    read: ToolWording<'_>,
    bash: ToolWording<'_>,
    edit: ToolWording<'_>,
    write: ToolWording<'_>,
    configure: impl FnOnce(BashTool) -> BashTool,
) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(ReadTool::presented(ReadPresentation::Pi).with_wording(&read)),
        Arc::new(configure(
            BashTool::presented(BashPresentation::Pi, shape)
                .with_wording(&bash)
                .with_shell_session(),
        )),
        Arc::new(EditTool::presented(EditPresentation::Pi).with_wording(&edit)),
        Arc::new(
            WriteTool::presented(WritePresentation::Pi)
                .with_wording(&write)
                .with_receipt(|path, _| format!("Successfully wrote to {path}")),
        ),
    ]
}
