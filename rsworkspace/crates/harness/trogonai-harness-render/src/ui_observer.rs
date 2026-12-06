//! Opt-in terminal UI frame observer for deterministic local diagnosis.
//!
//! The observer writes only through host capabilities and never emits terminal bytes.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use thiserror::Error;
use trogonai_harness_host::{Environment, FileSystem, FsError, Timer, Tracer};
use trogonai_harness_types::ToolActivityKind;

use crate::frame_surface::{FrameSurface, FrameSurfaceError};
use crate::paint_plan::{CellOwner, PaintPlan};
use crate::transcript_blocks::{CommandOutputStream, LineProvenance, RowProvenance, TranscriptEntryClass};

mod constants;
use constants::{ARM_LIMIT, OBSERVE_DIR_VARIABLE, RELEASE_POLL_INTERVAL};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum ObserverState {
    #[default]
    Unknown,
    Disabled,
    Enabled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ArmKind {
    Normal,
    AlternateScreen,
}

impl ArmKind {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "normal" => Some(Self::Normal),
            "alternate_screen" => Some(Self::AlternateScreen),
            _ => None,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::AlternateScreen => "alternate_screen",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ActivityKind {
    None,
    TurnThinking,
    ToolSlot,
}

impl ActivityKind {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "turn_thinking" => Some(Self::TurnThinking),
            "tool_slot" => Some(Self::ToolSlot),
            _ => None,
        }
    }
}

struct Arm {
    kind: ArmKind,
    scenario: String,
    checkpoint: String,
    sequence_floor: u64,
    activity_kind: Option<ActivityKind>,
    stream_active: Option<bool>,
    completed_assistant_presentation_tail: Option<bool>,
    contains: Option<String>,
}

/// Host services used by [`UiObserver`].
pub struct UiObserverContext<'a> {
    /// Process environment.
    pub environment: &'a dyn Environment,
    /// File access.
    pub files: &'a dyn FileSystem,
    /// Wait capability used by the one-shot release latch.
    pub timer: &'a dyn Timer,
    /// Optional diagnostic trace.
    pub tracer: Option<&'a Tracer>,
    /// Records a scenario marker in the active terminal tape.
    pub record_marker: &'a dyn Fn(&str),
}

/// Activity metadata written beside a normal frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObservedActivity<'a> {
    /// No activity is visible.
    None,
    /// Turn-level thinking text.
    TurnThinking {
        /// Visible label.
        label: &'a str,
    },
    /// Tool-level activity.
    ToolSlot {
        /// Transcript entry identity.
        entry_id: u32,
        /// Whether the tool is still running.
        active: bool,
        /// Coarse tool kind.
        tool_kind: ToolActivityKind,
        /// Label used before the tool is identified.
        fallback_label: &'a str,
        /// Concurrent turn-level thinking text.
        thinking_label: Option<&'a str>,
    },
}

/// Inputs captured after a normal frame commits.
pub struct NormalFrameInput<'a> {
    /// Committed frame surface.
    pub surface: &'a FrameSurface,
    /// Plan used to build the committed surface.
    pub plan: &'a PaintPlan,
    /// Transcript source attached to physical rows.
    pub row_provenance: &'a [RowProvenance],
    /// Visible activity.
    pub activity: ObservedActivity<'a>,
    /// Whether assistant streaming is active.
    pub stream_active: bool,
    /// Whether the visible tail is a completed assistant presentation.
    pub completed_assistant_presentation_tail: bool,
}

/// Inputs captured after an alternate-screen approval frame commits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AlternateScreenInput {
    /// Approval request identity.
    pub request_id: u64,
    /// Terminal rows.
    pub rows: u16,
    /// Terminal columns.
    pub cols: u16,
    /// Whether file identity is visible.
    pub file_identity_visible: bool,
    /// Whether every decision control is visible.
    pub all_decision_controls_visible: bool,
    /// Whether changed content or its notice is visible.
    pub changed_or_notice_visible: bool,
    /// Whether the approval document can scroll.
    pub document_scrollable: bool,
}

/// One process-local UI observation session.
#[derive(Debug, Default)]
pub struct UiObserver {
    state: ObserverState,
    root: PathBuf,
    next_sequence: u64,
    selected: bool,
}

impl UiObserver {
    /// Returns whether observation is configured, initializing it on first use.
    pub async fn enabled(&mut self, context: &UiObserverContext<'_>) -> bool {
        self.ensure_configured(context).await;
        self.state == ObserverState::Enabled
    }

    /// Records a committed normal frame and services an armed one-shot latch.
    pub async fn observe_normal_frame(&mut self, context: &UiObserverContext<'_>, input: NormalFrameInput<'_>) {
        if !self.enabled(context).await {
            return;
        }
        self.next_sequence += 1;
        let sequence = self.next_sequence;
        if let Err(error) = self.write_normal_record(context.files, sequence, &input).await {
            self.disable_after_error(context, "normal_frame", &error);
            return;
        }
        if let Err(error) = self.select_if_armed(context, sequence, &input).await {
            self.disable_after_error(context, "normal_latch", &error);
        }
    }

    /// Records a committed alternate-screen frame and services its armed latch.
    pub async fn observe_alternate_screen(&mut self, context: &UiObserverContext<'_>, input: AlternateScreenInput) {
        if !self.enabled(context).await {
            return;
        }
        self.next_sequence += 1;
        let sequence = self.next_sequence;
        if let Err(error) = self.write_alternate_screen_record(context.files, sequence, input).await {
            self.disable_after_error(context, "alternate_screen", &error);
            return;
        }
        if let Err(error) = self.select_alternate_if_armed(context, sequence, input).await {
            self.disable_after_error(context, "alternate_latch", &error);
        }
    }

    async fn ensure_configured(&mut self, context: &UiObserverContext<'_>) {
        if self.state != ObserverState::Unknown {
            return;
        }
        let Some(raw_root) = context.environment.var(OBSERVE_DIR_VARIABLE) else {
            self.state = ObserverState::Disabled;
            return;
        };
        let root = raw_root.trim_matches(|character| matches!(character, ' ' | '\t' | '\r' | '\n'));
        if root.is_empty() || !Path::new(root).is_absolute() {
            self.state = ObserverState::Disabled;
            self.trace(
                context,
                &format!(
                    "disabled invalid_observe_dir absolute_required={}",
                    !Path::new(root).is_absolute()
                ),
            );
            return;
        }
        let root = PathBuf::from(root);
        if let Err(error) = context.files.create_dir_all(&root).await {
            self.state = ObserverState::Disabled;
            self.trace(context, &format!("disabled mkdir err={error}"));
            return;
        }
        if let Err(error) = context.files.write(&root.join("frames.jsonl"), b"").await {
            self.state = ObserverState::Disabled;
            self.trace(context, &format!("disabled frames_open err={error}"));
            return;
        }
        self.root = root;
        self.state = ObserverState::Enabled;
        self.trace(context, "enabled");
    }

    fn disable_after_error(&mut self, context: &UiObserverContext<'_>, operation: &str, error: &ObserverError) {
        self.trace(context, &format!("disabled operation={operation} err={error}"));
        self.root.clear();
        self.state = ObserverState::Disabled;
    }

    fn trace(&self, context: &UiObserverContext<'_>, message: &str) {
        if let Some(tracer) = context.tracer {
            tracer.log("ui_observer", message);
        }
    }

    async fn write_normal_record(
        &self,
        files: &dyn FileSystem,
        sequence: u64,
        input: &NormalFrameInput<'_>,
    ) -> Result<(), ObserverError> {
        let mut output = format!(
            "{{\"sequence\":{sequence},\"kind\":\"normal_frame\",\"rows\":{},\"cols\":{},\"bands\":{{\"transcript\":[{},{}],\"activity\":[{},{}],\"footer\":[{},{}]}},\"activity\":{}",
            input.plan.layout.rows(),
            input.plan.layout.cols(),
            input.plan.transcript_band.top,
            input.plan.transcript_band.bottom,
            input.plan.activity_band.top,
            input.plan.activity_band.bottom,
            input.plan.footer_band.top,
            input.plan.footer_band.bottom,
            activity_json(input.activity)?,
        );
        write!(
            output,
            ",\"stream_active\":{},\"completed_assistant_presentation_tail\":{},\"visible_rows\":[",
            input.stream_active, input.completed_assistant_presentation_tail
        )
        .expect("writing to a string cannot fail");
        for observed in observed_rows(input)? {
            if observed.row > 1 {
                output.push(',');
            }
            write!(
                output,
                "{{\"row\":{},\"owner\":\"{}\",\"text\":{},\"provenance\":{}}}",
                observed.row,
                observed.owner.name(),
                serde_json::to_string(&observed.text)?,
                provenance_json(observed.provenance)?
            )
            .expect("writing to a string cannot fail");
        }
        output.push_str("]}\n");
        self.write_frame_bytes(files, output.as_bytes()).await
    }

    async fn write_alternate_screen_record(
        &self,
        files: &dyn FileSystem,
        sequence: u64,
        input: AlternateScreenInput,
    ) -> Result<(), ObserverError> {
        let output = format!(
            "{{\"sequence\":{sequence},\"kind\":\"alternate_screen\",\"request_id\":{},\"rows\":{},\"cols\":{},\"file_identity_visible\":{},\"all_decision_controls_visible\":{},\"changed_or_notice_visible\":{},\"document_scrollable\":{}}}\n",
            input.request_id,
            input.rows,
            input.cols,
            input.file_identity_visible,
            input.all_decision_controls_visible,
            input.changed_or_notice_visible,
            input.document_scrollable,
        );
        self.write_frame_bytes(files, output.as_bytes()).await
    }

    async fn write_frame_bytes(&self, files: &dyn FileSystem, bytes: &[u8]) -> Result<(), ObserverError> {
        if self.state != ObserverState::Enabled {
            return Err(ObserverError::NotConfigured);
        }
        files.append(&self.root.join("frames.jsonl"), bytes).await?;
        Ok(())
    }

    async fn select_if_armed(
        &mut self,
        context: &UiObserverContext<'_>,
        sequence: u64,
        input: &NormalFrameInput<'_>,
    ) -> Result<(), ObserverError> {
        let Some(arm) = self.read_arm(context.files).await? else {
            return Ok(());
        };
        if self.selected
            || arm.kind != ArmKind::Normal
            || sequence <= arm.sequence_floor
            || !activity_matches(arm.activity_kind, input.activity)
            || arm
                .stream_active
                .is_some_and(|expected| expected != input.stream_active)
            || arm
                .completed_assistant_presentation_tail
                .is_some_and(|expected| expected != input.completed_assistant_presentation_tail)
        {
            return Ok(());
        }
        if let Some(needle) = arm.contains.as_deref()
            && !surface_contains_text(input.surface, input.plan, needle)?
        {
            return Ok(());
        }
        self.selected = true;
        self.write_selection_artifacts(context, sequence, &arm, input).await
    }

    async fn select_alternate_if_armed(
        &mut self,
        context: &UiObserverContext<'_>,
        sequence: u64,
        input: AlternateScreenInput,
    ) -> Result<(), ObserverError> {
        let Some(arm) = self.read_arm(context.files).await? else {
            return Ok(());
        };
        if self.selected || arm.kind != ArmKind::AlternateScreen || sequence <= arm.sequence_floor {
            return Ok(());
        }
        self.selected = true;
        let summary = format!(
            "sequence: {sequence}\nkind: alternate_screen\nrequest_id: {}\nrows: {}\ncols: {}\nfile_identity_visible: {}\nall_decision_controls_visible: {}\nchanged_or_notice_visible: {}\ndocument_scrollable: {}\n",
            input.request_id,
            input.rows,
            input.cols,
            input.file_identity_visible,
            input.all_decision_controls_visible,
            input.changed_or_notice_visible,
            input.document_scrollable,
        );
        self.write_artifact(context.files, "frame-summary.txt", summary.as_bytes())
            .await?;
        self.write_checkpoint_and_wait(context, sequence, &arm).await
    }

    async fn write_selection_artifacts(
        &self,
        context: &UiObserverContext<'_>,
        sequence: u64,
        arm: &Arm,
        input: &NormalFrameInput<'_>,
    ) -> Result<(), ObserverError> {
        let mut summary = format!(
            "sequence: {sequence}\nkind: normal_frame\nrows: {}\ncols: {}\nstream_active: {}\ncompleted_assistant_presentation_tail: {}\n",
            input.plan.layout.rows(),
            input.plan.layout.cols(),
            input.stream_active,
            input.completed_assistant_presentation_tail,
        );
        for observed in observed_rows(input)? {
            write!(summary, "{: >3} {}", observed.row, observed.owner.name()).expect("writing to a string cannot fail");
            if let Some(source) = observed.provenance {
                write!(summary, " {}", provenance_summary(source)).expect("writing to a string cannot fail");
            }
            if !observed.text.is_empty() {
                write!(summary, " {}", observed.text).expect("writing to a string cannot fail");
            }
            summary.push('\n');
        }
        self.write_artifact(context.files, "frame-summary.txt", summary.as_bytes())
            .await?;
        self.write_checkpoint_and_wait(context, sequence, arm).await
    }

    async fn write_checkpoint_and_wait(
        &self,
        context: &UiObserverContext<'_>,
        sequence: u64,
        arm: &Arm,
    ) -> Result<(), ObserverError> {
        (context.record_marker)(&format!(
            "ui-observer:{}:{}:frame:{sequence}",
            arm.scenario, arm.checkpoint
        ));
        let checkpoint = format!(
            "{{\"scenario\":{},\"checkpoint\":{},\"sequence\":{sequence},\"kind\":\"{}\"}}\n",
            serde_json::to_string(&arm.scenario)?,
            serde_json::to_string(&arm.checkpoint)?,
            arm.kind.name(),
        );
        self.write_artifact(context.files, "checkpoint.json", checkpoint.as_bytes())
            .await?;
        let release = self.root.join("release");
        loop {
            match context.files.metadata(&release).await {
                Ok(_) => return Ok(()),
                Err(FsError::NotFound(_)) => context.timer.sleep(RELEASE_POLL_INTERVAL).await,
                Err(error) => return Err(error.into()),
            }
        }
    }

    async fn write_artifact(&self, files: &dyn FileSystem, name: &str, contents: &[u8]) -> Result<(), ObserverError> {
        files.write(&self.root.join(name), contents).await?;
        Ok(())
    }

    async fn read_arm(&self, files: &dyn FileSystem) -> Result<Option<Arm>, ObserverError> {
        let path = self.root.join("arm");
        let bytes = match files.read_prefix(&path, ARM_LIMIT).await {
            Ok(bytes) => bytes,
            Err(FsError::NotFound(_)) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let text = String::from_utf8(bytes).map_err(|_| ObserverError::InvalidArm)?;
        parse_arm(&text).map(Some)
    }
}

#[derive(Debug, Error)]
enum ObserverError {
    #[error("observer is not configured")]
    NotConfigured,
    #[error("invalid observer arm")]
    InvalidArm,
    #[error(transparent)]
    FileSystem(#[from] FsError),
    #[error(transparent)]
    FrameSurface(#[from] FrameSurfaceError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

fn parse_arm(text: &str) -> Result<Arm, ObserverError> {
    let mut kind = None;
    let mut scenario = None;
    let mut checkpoint = None;
    let mut sequence_floor = None;
    let mut activity_kind = None;
    let mut stream_active = None;
    let mut completed_assistant_presentation_tail = None;
    let mut contains = None;
    for line in text.split('\n') {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim_matches(|character| matches!(character, ' ' | '\t' | '\r'));
        let value = value.trim_matches(|character| matches!(character, ' ' | '\t' | '\r'));
        match key {
            "kind" => kind = ArmKind::parse(value),
            "scenario" => scenario = Some(value.to_owned()),
            "checkpoint" => checkpoint = Some(value.to_owned()),
            "sequence_floor" => sequence_floor = value.parse().ok(),
            "activity_kind" => {
                activity_kind = Some(ActivityKind::parse(value).ok_or(ObserverError::InvalidArm)?);
            }
            "stream_active" => {
                stream_active = Some(parse_arm_bool(value).ok_or(ObserverError::InvalidArm)?);
            }
            "completed_assistant_presentation_tail" => {
                completed_assistant_presentation_tail = Some(parse_arm_bool(value).ok_or(ObserverError::InvalidArm)?);
            }
            "contains" => contains = Some(value.to_owned()),
            _ => {}
        }
    }
    Ok(Arm {
        kind: kind.ok_or(ObserverError::InvalidArm)?,
        scenario: scenario.ok_or(ObserverError::InvalidArm)?,
        checkpoint: checkpoint.ok_or(ObserverError::InvalidArm)?,
        sequence_floor: sequence_floor.ok_or(ObserverError::InvalidArm)?,
        activity_kind,
        stream_active,
        completed_assistant_presentation_tail,
        contains,
    })
}

fn parse_arm_bool(value: &str) -> Option<bool> {
    match value {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn activity_matches(expected: Option<ActivityKind>, activity: ObservedActivity<'_>) -> bool {
    let Some(expected) = expected else {
        return true;
    };
    let actual = match activity {
        ObservedActivity::None => ActivityKind::None,
        ObservedActivity::TurnThinking { .. } => ActivityKind::TurnThinking,
        ObservedActivity::ToolSlot { .. } => ActivityKind::ToolSlot,
    };
    actual == expected
}

fn surface_contains_text(surface: &FrameSurface, plan: &PaintPlan, needle: &str) -> Result<bool, FrameSurfaceError> {
    if needle.is_empty() {
        return Ok(true);
    }
    let target = surface.copy_to_target_grid()?;
    for row in 1..=plan.layout.rows() {
        let mut text = String::new();
        target.row_text(row, &mut text);
        if text.contains(needle) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ObservedOwner {
    PreservedShell,
    Transcript,
    Activity,
    ActivityOverlay,
    Footer,
    Gap,
    DiagnosticClear,
}

impl ObservedOwner {
    const fn name(self) -> &'static str {
        match self {
            Self::PreservedShell => "preserved_shell",
            Self::Transcript => "transcript",
            Self::Activity => "activity",
            Self::ActivityOverlay => "activity_overlay",
            Self::Footer => "footer",
            Self::Gap => "gap",
            Self::DiagnosticClear => "diagnostic_clear",
        }
    }
}

struct ObservedRow {
    row: u16,
    text: String,
    owner: ObservedOwner,
    provenance: Option<LineProvenance>,
}

fn observed_rows(input: &NormalFrameInput<'_>) -> Result<Vec<ObservedRow>, FrameSurfaceError> {
    let target = input.surface.copy_to_target_grid()?;
    let mut rows = Vec::with_capacity(usize::from(input.plan.layout.rows()));
    for row in 1..=input.plan.layout.rows() {
        let mut text = String::new();
        target.row_text_trimmed(row, &mut text);
        let raw_provenance = provenance_for_row(input.row_provenance, row);
        let owner = observed_owner(input.surface, input.plan, row, raw_provenance.is_some());
        rows.push(ObservedRow {
            row,
            text,
            owner,
            provenance: raw_provenance
                .or_else(|| (owner == ObservedOwner::Transcript).then_some(LineProvenance::EmptyTranscript)),
        });
    }
    Ok(rows)
}

fn observed_owner(
    surface: &FrameSurface,
    plan: &PaintPlan,
    row: u16,
    has_transcript_provenance: bool,
) -> ObservedOwner {
    let mut has_transcript = false;
    let mut has_activity = false;
    let mut has_footer = false;
    let mut has_gap = false;
    let mut has_diagnostic = false;
    for col in 1..=plan.layout.cols() {
        let Some(cell) = surface.cell_at(row, col) else {
            continue;
        };
        match cell.owner {
            CellOwner::DiagnosticClear => has_diagnostic = true,
            CellOwner::Footer => has_footer = true,
            CellOwner::Activity => has_activity = true,
            CellOwner::Gap => has_gap = true,
            CellOwner::Transcript => has_transcript = true,
            CellOwner::PreservedShell => {}
        }
    }
    if has_diagnostic {
        ObservedOwner::DiagnosticClear
    } else if has_footer {
        ObservedOwner::Footer
    } else if has_activity {
        if has_transcript_provenance {
            ObservedOwner::ActivityOverlay
        } else {
            ObservedOwner::Activity
        }
    } else if has_gap {
        ObservedOwner::Gap
    } else if has_transcript {
        ObservedOwner::Transcript
    } else {
        ObservedOwner::PreservedShell
    }
}

fn provenance_for_row(rows: &[RowProvenance], row: u16) -> Option<LineProvenance> {
    rows.iter().find(|item| item.row == row).map(|item| item.source)
}

fn activity_json(activity: ObservedActivity<'_>) -> Result<String, serde_json::Error> {
    match activity {
        ObservedActivity::None => Ok("{\"kind\":\"none\"}".to_owned()),
        ObservedActivity::TurnThinking { label } => Ok(format!(
            "{{\"kind\":\"turn_thinking\",\"label\":{}}}",
            serde_json::to_string(label)?
        )),
        ObservedActivity::ToolSlot {
            entry_id,
            active,
            tool_kind,
            fallback_label,
            thinking_label,
        } => Ok(format!(
            "{{\"kind\":\"tool_slot\",\"entry_id\":{entry_id},\"active\":{active},\"tool_kind\":\"{}\",\"fallback_label\":{},\"thinking_label\":{}}}",
            tool_activity_kind_name(tool_kind),
            serde_json::to_string(fallback_label)?,
            match thinking_label {
                Some(label) => serde_json::to_string(label)?,
                None => "null".to_owned(),
            }
        )),
    }
}

const fn tool_activity_kind_name(kind: ToolActivityKind) -> &'static str {
    match kind {
        ToolActivityKind::Read => "read",
        ToolActivityKind::List => "list",
        ToolActivityKind::Write => "write",
        ToolActivityKind::Edit => "edit",
        ToolActivityKind::Open => "open",
        ToolActivityKind::Command => "command",
        ToolActivityKind::Subagent => "subagent",
        ToolActivityKind::Ask => "ask",
        ToolActivityKind::Mcp => "mcp",
    }
}

fn provenance_json(provenance: Option<LineProvenance>) -> Result<String, serde_json::Error> {
    let Some(source) = provenance else {
        return Ok("null".to_owned());
    };
    match source {
        LineProvenance::Entry {
            entry_id,
            entry_class,
            projection_part,
        } => Ok(format!(
            "{{\"kind\":\"entry\",\"entry_id\":{entry_id},\"entry_class\":\"{}\",\"projection_part\":\"{projection_part:?}\"}}",
            entry_class_name(entry_class)
        )),
        LineProvenance::FoldedCommandOutput { entry_id, stream } => Ok(format!(
            "{{\"kind\":\"folded_command_output\",\"entry_id\":{},\"stream\":\"{}\"}}",
            entry_id.map_or_else(|| "null".to_owned(), |id| id.to_string()),
            command_output_stream_name(stream)
        )),
        LineProvenance::BlockSeparator => Ok("{\"kind\":\"block_separator\"}".to_owned()),
        LineProvenance::BoundaryBlank => Ok("{\"kind\":\"boundary_blank\"}".to_owned()),
        LineProvenance::CappedContinuation => Ok("{\"kind\":\"capped_continuation\"}".to_owned()),
        LineProvenance::Unattributed => Ok("{\"kind\":\"unattributed\"}".to_owned()),
        LineProvenance::EmptyTranscript => Ok("{\"kind\":\"empty_transcript\"}".to_owned()),
    }
}

fn provenance_summary(source: LineProvenance) -> String {
    match source {
        LineProvenance::Entry {
            entry_id,
            entry_class,
            projection_part,
        } => format!("entry:{entry_id}:{}:{projection_part:?}", entry_class_name(entry_class)),
        LineProvenance::FoldedCommandOutput { entry_id, stream } => format!(
            "folded_command_output:{}:{}",
            entry_id.map_or_else(|| "none".to_owned(), |id| id.to_string()),
            command_output_stream_name(stream)
        ),
        LineProvenance::BlockSeparator => "block_separator".to_owned(),
        LineProvenance::BoundaryBlank => "boundary_blank".to_owned(),
        LineProvenance::CappedContinuation => "capped_continuation".to_owned(),
        LineProvenance::Unattributed => "unattributed".to_owned(),
        LineProvenance::EmptyTranscript => "empty_transcript".to_owned(),
    }
}

const fn command_output_stream_name(stream: CommandOutputStream) -> &'static str {
    match stream {
        CommandOutputStream::Stdout => "stdout",
        CommandOutputStream::Stderr => "stderr",
    }
}

const fn entry_class_name(class: TranscriptEntryClass) -> &'static str {
    match class {
        TranscriptEntryClass::UserTurn => "user_turn",
        TranscriptEntryClass::AssistantTurn => "assistant_turn",
        TranscriptEntryClass::AssistantTable => "assistant_table",
        TranscriptEntryClass::AssistantCodeBlock => "assistant_code_block",
        TranscriptEntryClass::AssistantThematicRule => "assistant_thematic_rule",
        TranscriptEntryClass::Welcome => "welcome",
        TranscriptEntryClass::TurnSummary => "turn_summary",
        TranscriptEntryClass::ToolStatus => "tool_status",
        TranscriptEntryClass::CommandOutput => "command_output",
        TranscriptEntryClass::DiffBlock => "diff_block",
        TranscriptEntryClass::SystemNotice => "system_notice",
        TranscriptEntryClass::ContextNotice => "context_notice",
        TranscriptEntryClass::ErrorNotice => "error_notice",
        TranscriptEntryClass::CancelNotice => "cancel_notice",
        TranscriptEntryClass::SubagentStatus => "subagent_status",
        TranscriptEntryClass::UnknownRaw => "unknown_raw",
    }
}

#[cfg(test)]
mod tests;
