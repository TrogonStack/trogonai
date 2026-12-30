#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! FreeHand: an agent with one `bash` tool and its own conversation on disk.
//!
//! The model works through Bash and can edit its transcript. Fallback
//! compaction counts the last input and estimates the new reply before
//! comparing with the window less [`FREEHAND_SUMMARY_RESERVE`]. The first
//! prompt includes workspace guidance, skills and the working directory.
//!
//! [`freehand`] states the style. Native builds also provide launchers for
//! the person's existing profile, provider and model.

mod constants;
#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(test)]
mod tests;
mod wording;

use std::sync::Arc;

use trogonai_harness_agent::builtin_prompt::AgentDefinition;
use trogonai_harness_agent::model_call_hook::ModelCallHook;
use trogonai_harness_agent::runtime_config::ResponsesSummary;
use trogonai_harness_agent::runtime_config::{HistoryStrategy, ReplyPolicy, StepLimitPolicy, StepPacing, TurnPolicy};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::provider::{
    ResponsesCacheFormat, ResponsesInstructions, ResponsesMessages, ResponsesOutputLimit, ResponsesPresentation,
};
use trogonai_harness_contracts::{PermissionMode, Tool};
use trogonai_harness_host::FileSystem;
use trogonai_harness_style::{
    BashPresentation, BashTool, FREEHAND_INSTRUCTION_FILES, InstructionDiscovery, InstructionOrigin,
    InstructionPlacement, InstructionWalk, Opening, OpeningFacts, OpeningKind, OutputShape, SessionFiles,
    SkillCollision, SkillRoot, Style, ToolWording, TranscriptFile, named_reasoning,
};

pub use constants::{
    FREEHAND_KEEP_RECENT, FREEHAND_REASONING, FREEHAND_STEP_LIMIT, FREEHAND_SUMMARY_RESERVE, STYLE_NAME,
};
#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    FreeHandError, Launch, launch, launch_with_bash, launch_with_tools, open, open_with_host, reopen, run,
};

/// FreeHand guidance with workspace-only access until the host supplies trust,
/// the repository root and any grants for parent or user files.
#[must_use]
pub fn freehand_instructions(workspace: &std::path::Path) -> InstructionDiscovery<'_> {
    InstructionDiscovery {
        walk: InstructionWalk::ProjectRootToCwd,
        cwd: Some(workspace),
        project_root: Some(workspace),
        ..InstructionDiscovery::workspace_root(workspace, &FREEHAND_INSTRUCTION_FILES)
    }
}

/// Workspace skill directories FreeHand can list with the workspace grant.
#[must_use]
pub fn freehand_skill_roots(workspace: &std::path::Path) -> Vec<SkillRoot> {
    vec![
        SkillRoot {
            directory: workspace.join(".agents").join("skills"),
            origin: InstructionOrigin::Project,
        },
        SkillRoot {
            directory: workspace.join(".freehand").join("skills"),
            origin: InstructionOrigin::Project,
        },
    ]
}

/// First-user opening FreeHand composes from the workspace and host cwd.
///
/// The caller can supply more facts before composition. The native launcher
/// provides a local date, platform, shell name and any workspace-local Git root.
#[must_use]
pub fn freehand_opening<'a>(workspace: &'a std::path::Path, skill_roots: &'a [SkillRoot]) -> Opening<'a> {
    Opening {
        kind: OpeningKind::TaskFile(wording::first_user),
        collision: SkillCollision::LaterWins,
        max_instruction_chars: Some(40_000),
        facts: OpeningFacts {
            cwd: workspace,
            date: None,
            os: None,
            arch: None,
            shell: None,
            git_root: None,
            model: None,
            tools: &["bash"],
            docs: None,
            integrations: &[],
            include_environment: true,
        },
        skill_roots,
        replace_candidates: &[],
        append_candidates: &[],
    }
}

/// The FreeHand style.
#[must_use]
pub fn freehand() -> Style {
    Style {
        name: STYLE_NAME,
        definition,
        tools: bash_only,
        output: OutputShape::freehand(),
        instruction_files: &FREEHAND_INSTRUCTION_FILES,
        instruction_placement: InstructionPlacement::BeforeFirstPrompt,
        history: HistoryStrategy::Fallback {
            reserve: FREEHAND_SUMMARY_RESERVE,
            keep_recent: FREEHAND_KEEP_RECENT,
        },
        pacing: StepPacing::Silent,
        turn_policy: TurnPolicy {
            responses: ResponsesPresentation {
                omit_tool_strict: true,
                implicit_auto_choice: true,
                instructions: ResponsesInstructions::TopLevel,
                messages: ResponsesMessages::Explicit,
                omit_reasoning_summary: true,
                output_limit: ResponsesOutputLimit::ProviderWindow,
                session_cache: Some(ResponsesCacheFormat::Compact),
                parallel_tool_calls: Some(true),
                include_empty_tools: true,
                replay_item_ids: false,
                developer_status: true,
            },
            responses_summary: Some(ResponsesSummary {
                prompt: Some(&constants::SUMMARY),
                active_prompt: Some(&constants::ACTIVE_SUMMARY),
                ceiling: std::num::NonZeroU32::new(16_384),
                share_cache: true,
            }),
            tool_errors: trogonai_harness_contracts::provider::ToolErrorPresentation::Verbatim,
            replies: ReplyPolicy {
                empty_retries: 2,
                retry_delay: std::time::Duration::from_millis(200),
                continue_cutoff: true,
            },
            stall_until_limit: true,
            on_limit: StepLimitPolicy::ReturnNotice("max_turns"),
        },
        steps: MaxAgentSteps::from_count(FREEHAND_STEP_LIMIT),
        effort: named_reasoning(FREEHAND_REASONING),
        permission: PermissionMode::Yolo,
        notes_review: false,
        call_hook: Some(transcript_hook),
        title_call: false,
    }
}

/// What FreeHand tells the model, naming where this session keeps its files.
#[must_use]
pub fn system_prompt(paths: &SessionFiles) -> String {
    wording::system(paths.transcript())
}

fn definition(paths: &SessionFiles) -> AgentDefinition {
    AgentDefinition::verbatim_system_prompt(system_prompt(paths))
}

fn bash_only(shape: OutputShape) -> Vec<Arc<dyn Tool>> {
    tools_with_bash(shape, std::convert::identity)
}

/// Use the stock tool descriptions and configure only the command binding.
#[must_use]
pub fn tools_with_bash(shape: OutputShape, configure: impl FnOnce(BashTool) -> BashTool) -> Vec<Arc<dyn Tool>> {
    tools_with_account(shape, "the current user", configure)
}

/// Select the display label for an isolated profile. The label grants no authority.
#[must_use]
pub fn tools_with_account(
    shape: OutputShape,
    label: &str,
    configure: impl FnOnce(BashTool) -> BashTool,
) -> Vec<Arc<dyn Tool>> {
    configured_tools(shape, wording::bash(&wording::description(label)), configure)
}

/// Compose the same ordered tools with caller-supplied descriptions.
/// Input checking, approval, execution and output shaping stay with each tool.
#[must_use]
pub fn tools_with_wording(shape: OutputShape, bash: ToolWording<'_>) -> Vec<Arc<dyn Tool>> {
    configured_tools(shape, bash, std::convert::identity)
}

fn configured_tools(
    shape: OutputShape,
    bash: ToolWording<'_>,
    configure: impl FnOnce(BashTool) -> BashTool,
) -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(configure(
        BashTool::presented(BashPresentation::FreeHand, shape)
            .with_wording(&bash)
            .with_shell_session(),
    ))]
}

fn transcript_hook(files: Arc<dyn FileSystem>, paths: SessionFiles) -> Arc<dyn ModelCallHook> {
    Arc::new(TranscriptFile::new(files, paths).with_response_notes())
}
