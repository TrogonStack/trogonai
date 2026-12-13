//! Completion coordination at the boundary between input and application state.

use trogonai_harness_commands::{
    SlashRegistry, arg_completion_anchor, first_slash_completion, nth_slash_completion, slash_completion_count,
    slash_completion_prefix,
};
use trogonai_harness_host::Tracer;
use trogonai_harness_input::{
    Editor, Highlight, ImageBlocks, InlinePickerKind, ModelPickerStage, WriteOutcome, is_bare_model_command_at_cursor,
    is_file_picker_terminator,
};
use trogonai_harness_skills::{MenuView, Skill, SourceFilter, first_name_completion};
use trogonai_harness_text::{PickerPath, TextCursor, visible_width};
use trogonai_harness_types::{MenuStep, ModelId, Span, Window};
use trogonai_harness_workspace::{CandidateKind, FileCompletion, PathUnavailableError, WorkspaceRuntime};

pub use crate::constants::FILE_PICKER_COMPLETION_CAP;

/// A skill-name suffix that can be accepted into the composer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InlineSkillCompletion<'a> {
    /// The skill whose name is being completed.
    pub skill: &'a Skill,
    /// The untyped suffix of the skill name.
    pub suffix: &'a str,
    /// First byte replaced when the completion is accepted.
    pub replace_start: usize,
    /// First byte after the replaced range.
    pub replace_end: usize,
}

/// A slash-command suffix that can be accepted into the composer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InlineSlashCompletion<'a> {
    /// The untyped suffix of the command.
    pub suffix: &'a str,
}

/// The inline completion currently visible after the cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlineCompletion<'a> {
    /// A skill mention beginning with `$`.
    Skill(InlineSkillCompletion<'a>),
    /// A slash command.
    Slash(InlineSlashCompletion<'a>),
}

impl<'a> InlineCompletion<'a> {
    /// The bytes drawn after the cursor and inserted on acceptance.
    #[must_use]
    pub const fn suffix(self) -> &'a str {
        match self {
            Self::Skill(completion) => completion.suffix,
            Self::Slash(completion) => completion.suffix,
        }
    }
}

/// Whether accepting a completion changed the composer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionAcceptance {
    /// No completion currently owns the composer.
    Inactive,
    /// The selected completion was inserted.
    Accepted,
    /// The completion was valid, but its expanded text exceeded the input limit.
    LimitExceeded,
}

/// Surface state that decides whether an inline picker may be shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompletionSurface {
    /// Cells available after the cursor on its current row.
    pub available_inline_cells: usize,
    /// A question or approval prompt owns the footer.
    pub prompt_active: bool,
    /// A catalog-style menu owns the footer.
    pub catalog_menu_active: bool,
    /// A model response is currently streaming.
    pub stream_active: bool,
    /// The queued-prompt review owns the composer during streaming.
    pub queue_review_visible: bool,
}

impl CompletionSurface {
    /// An idle composer with the given room after its cursor.
    #[must_use]
    pub const fn idle(available_inline_cells: usize) -> Self {
        Self {
            available_inline_cells,
            prompt_active: false,
            catalog_menu_active: false,
            stream_active: false,
            queue_review_visible: false,
        }
    }
}

/// One selectable root slash-completion row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompletionCandidate<'a> {
    /// A registered slash command.
    Slash(&'static str),
    /// A skill invocation, ranked after matching commands.
    Skill(&'a Skill),
}

/// Catalog facts consumed by the three-stage `/model` picker.
///
/// The catalog remains owned by the agent layer. Completion only needs its
/// filtered identifiers and the current selection, which keeps the
/// interactive input crate independent of the concrete cache.
pub trait ModelPickerCatalog {
    /// Up to `limit` model identifiers matching `query`, in presentation order.
    fn model_completions(&self, query: &str, limit: usize) -> Vec<ModelId>;

    /// The model currently selected for new turns.
    fn current_model(&self) -> Option<&ModelId>;
}

/// Coordinates completion queries, ranked candidates, movement, and acceptance.
///
/// Rust keeps this slice concrete: it borrows the candidate catalogs and receives the editor
/// and workspace runtime at the methods that act on them.
#[derive(Debug)]
pub struct CompletionRuntime<'catalog> {
    slash_registry: SlashRegistry<'catalog>,
    skills: &'catalog [Skill],
    surface: CompletionSurface,
}

impl<'catalog> CompletionRuntime<'catalog> {
    /// Builds completion coordination over the currently visible catalogs.
    #[must_use]
    pub const fn new(
        slash_registry: SlashRegistry<'catalog>,
        skills: &'catalog [Skill],
        surface: CompletionSurface,
    ) -> Self {
        Self {
            slash_registry,
            skills,
            surface,
        }
    }

    /// Whether a model-completion query currently owns the composer.
    #[must_use]
    fn has_model_query(&self, editor: &Editor) -> bool {
        editor.pickers().active_model_picker_query(editor.composer()).is_some()
    }

    /// Whether a file-completion query currently owns the composer.
    #[must_use]
    pub fn has_file_query(&self, editor: &Editor) -> bool {
        editor.pickers().active_file_picker_query(editor.composer()).is_some()
    }

    /// Root slash candidates in presentation order.
    ///
    /// Commands retain registry order. Skills follow them in the same
    /// prefix/substring/metadata and source-group ranking used by the skills
    /// menu. Argument completion never admits skills.
    #[must_use]
    fn slash_completion_candidates(&self, editor: &Editor) -> Vec<CompletionCandidate<'catalog>> {
        let Some(prefix) = slash_completion_prefix(self.slash_registry, editor.composer().text()) else {
            return Vec::new();
        };

        let command_count = slash_completion_count(self.slash_registry, prefix);
        let mut candidates = Vec::with_capacity(command_count);
        candidates.extend(
            (0..command_count)
                .filter_map(|index| nth_slash_completion(self.slash_registry, prefix, index))
                .map(CompletionCandidate::Slash),
        );
        if arg_completion_anchor(prefix).is_none() {
            candidates.extend(
                MenuView::new(self.skills, SourceFilter::All, &prefix[1..])
                    .skills_from(0)
                    .map(CompletionCandidate::Skill),
            );
        }
        candidates
    }

    /// Number of candidates for the active root slash query.
    #[must_use]
    fn slash_completion_candidate_count(&self, editor: &Editor) -> usize {
        self.slash_completion_candidates(editor).len()
    }

    /// Number of candidates for an active root slash query, before competing
    /// footer surfaces are considered.
    #[must_use]
    pub fn slash_completion_count(&self, editor: &Editor) -> usize {
        if !self.slash_query_active(editor) {
            return 0;
        }
        self.slash_completion_candidate_count(editor)
    }

    /// Number of root slash candidates that may currently be selected.
    #[must_use]
    fn visible_slash_completion_count(&self, editor: &Editor) -> usize {
        if !self.visible_slash_query_active(editor) {
            return 0;
        }
        self.slash_completion_candidate_count(editor)
    }

    /// The visible skill-name suffix after the cursor.
    #[must_use]
    fn visible_inline_skill_completion(&self, editor: &Editor) -> Option<InlineSkillCompletion<'catalog>> {
        if !self.inline_completion_surface_available()
            || editor.pickers().inline_picker_trigger_kind(editor.composer()) != Some(InlinePickerKind::Skill)
        {
            return None;
        }
        let query = editor.pickers().active_inline_skill_query(editor.composer())?;
        let matched = first_name_completion(self.skills, query.query())?;
        if !self.inline_suffix_can_render(matched.suffix) {
            return None;
        }
        Some(InlineSkillCompletion {
            skill: matched.skill,
            suffix: matched.suffix,
            replace_start: query.dollar_offset(),
            replace_end: query.token_start() + query.query().len(),
        })
    }

    /// The visible inline slash-command suffix after the cursor.
    #[must_use]
    fn visible_inline_slash_completion(&self, editor: &Editor) -> Option<InlineSlashCompletion<'static>> {
        if !self.inline_completion_surface_available()
            || editor.pickers().inline_picker_trigger_kind(editor.composer()) != Some(InlinePickerKind::Slash)
        {
            return None;
        }
        let query = editor.pickers().active_inline_slash_query(editor.composer())?;
        let command = first_slash_completion(self.slash_registry, query.prefix())?;
        let suffix = &command[query.prefix().len()..];
        self.inline_suffix_can_render(suffix)
            .then_some(InlineSlashCompletion { suffix })
    }

    /// The inline completion currently visible after the cursor.
    #[must_use]
    fn visible_inline_completion(&self, editor: &Editor) -> Option<InlineCompletion<'_>> {
        self.visible_inline_skill_completion(editor)
            .map(InlineCompletion::Skill)
            .or_else(|| {
                self.visible_inline_slash_completion(editor)
                    .map(InlineCompletion::Slash)
            })
    }

    /// Dismisses the picker that visibly owns the inline completion surface.
    #[must_use]
    pub fn dismiss_visible_inline_picker(&self, editor: &mut Editor) -> bool {
        let Some(kind) = self.visible_inline_picker_kind(editor) else {
            return false;
        };
        editor.pickers_mut().dismiss_inline_picker(kind);
        true
    }

    /// Collects the active file query's ranked candidates.
    ///
    /// # Errors
    ///
    /// Returns [`PathUnavailableError`] when an explicit query's directory cannot be
    /// listed.
    pub async fn file_completion_candidates(
        &self,
        editor: &Editor,
        workspace: &WorkspaceRuntime,
    ) -> Result<Vec<FileCompletion>, PathUnavailableError> {
        let Some(query) = editor.pickers().active_file_picker_query(editor.composer()) else {
            return Ok(Vec::new());
        };
        workspace
            .file_completions(query.query(), FILE_PICKER_COMPLETION_CAP)
            .await
    }

    /// Moves the file picker through the candidates for its current query.
    ///
    /// `visible_rows` is the row count the picker was last painted with.
    pub async fn route_file_picker_move(
        &self,
        editor: &mut Editor,
        workspace: &WorkspaceRuntime,
        step: MenuStep,
        visible_rows: u16,
    ) -> bool {
        if self.surface.stream_active && !self.surface.queue_review_visible {
            return false;
        }
        if !self.has_file_query(editor) {
            return false;
        }
        let count = match self.file_completion_candidates(editor, workspace).await {
            Ok(candidates) => candidates.len(),
            Err(_) => {
                editor.pickers_mut().reset_file_picker();
                return true;
            }
        };
        navigate_picker_options_within(editor.pickers_mut().file_highlight_mut(), count, step, visible_rows);
        true
    }

    /// Accepts the selected file candidate into the composer.
    ///
    /// The candidate is revalidated after collection. A stale indexed answer
    /// resets the selection and refreshes the index before returning inactive.
    async fn autocomplete_file_picker_selection(
        &self,
        editor: &mut Editor,
        workspace: &mut WorkspaceRuntime,
        tracer: &Tracer,
        images: Option<&mut ImageBlocks>,
        max_input_len: usize,
    ) -> CompletionAcceptance {
        let Some(query) = editor.pickers().active_file_picker_query(editor.composer()) else {
            return CompletionAcceptance::Inactive;
        };
        let query_text = query.query().to_owned();
        let replace_start = query.at_offset();
        let replace_end = query.token_start() + query.query().len();
        let query_was_quoted = query.is_quoted();

        let candidates = match workspace
            .file_completions(&query_text, FILE_PICKER_COMPLETION_CAP)
            .await
        {
            Ok(candidates) => candidates,
            Err(_) => {
                editor.pickers_mut().reset_file_picker();
                return CompletionAcceptance::Inactive;
            }
        };
        if candidates.is_empty() {
            return CompletionAcceptance::Inactive;
        }
        let index = editor.pickers().file_highlight().row() % candidates.len();
        let choice = &candidates[index];
        let Some(path) = PickerPath::new(&choice.path) else {
            editor.pickers_mut().reset_file_picker();
            return CompletionAcceptance::Inactive;
        };
        if !workspace
            .is_current_file_completion(&query_text, path.as_str(), choice.kind)
            .await
        {
            editor.pickers_mut().reset_file_picker();
            if WorkspaceRuntime::file_completions_depend_on_index(&query_text) {
                workspace.refresh_file_index().await;
            }
            return CompletionAcceptance::Inactive;
        }

        let tail = &editor.composer().text()[replace_end..];
        let reuses_terminator = tail
            .as_bytes()
            .first()
            .is_some_and(|byte| is_file_picker_terminator(*byte));
        let is_directory = choice.kind == CandidateKind::Directory;
        let uses_quote = query_was_quoted || path.needs_quotes();
        let mut replacement = String::with_capacity(1 + usize::from(uses_quote) + path.as_str().len() + 3);
        replacement.push('@');
        if uses_quote {
            replacement.push('"');
        }
        replacement.push_str(path.as_str());
        if is_directory {
            replacement.push('/');
        } else if uses_quote {
            replacement.push('"');
        }
        let separator_offset = replace_start + replacement.len();
        if !is_directory && !reuses_terminator {
            replacement.push(' ');
        }
        let cursor_after = replace_start + replacement.len() + usize::from(!is_directory && reuses_terminator);
        let replaced = Span::new(replace_start, replace_end).expect("an active file query is forward");
        let outcome = editor.replace_range_within(tracer, images, replaced, &replacement, cursor_after, max_input_len);
        match outcome {
            WriteOutcome::Written => {
                if !is_directory && !reuses_terminator {
                    let text = editor.composer().text().to_owned();
                    let cursor = editor.composer().cursor();
                    editor
                        .entities_mut()
                        .mark_file_completion_separator(&text, cursor, separator_offset);
                }
                if is_directory {
                    editor.pickers_mut().reset_file_picker();
                }
                CompletionAcceptance::Accepted
            }
            WriteOutcome::OverLimit => CompletionAcceptance::LimitExceeded,
            WriteOutcome::NothingToReplace => CompletionAcceptance::Inactive,
        }
    }

    /// Accepts Enter only when the file picker visibly owns the composer.
    pub async fn submit_file_picker_on_enter(
        &self,
        editor: &mut Editor,
        workspace: &mut WorkspaceRuntime,
        tracer: &Tracer,
        images: Option<&mut ImageBlocks>,
        max_input_len: usize,
    ) -> Option<CompletionAcceptance> {
        if self.visible_inline_picker_kind(editor) != Some(InlinePickerKind::File) {
            return None;
        }
        Some(
            self.autocomplete_file_picker_selection(editor, workspace, tracer, images, max_input_len)
                .await,
        )
    }

    /// Model identifiers projected for one picker query.
    ///
    /// An empty picker opened through "current model" keeps that model
    /// selectable even when the catalog's ordinary first page omitted it.
    #[must_use]
    fn model_picker_completions<C: ModelPickerCatalog>(
        &self,
        editor: &Editor,
        catalog: &C,
        query: &str,
    ) -> Vec<ModelId> {
        let mut completions = catalog.model_completions(query, FILE_PICKER_COMPLETION_CAP);
        completions.truncate(FILE_PICKER_COMPLETION_CAP);
        if !editor.pickers().model_anchor_current() || !query.is_empty() {
            return completions;
        }
        let Some(current) = catalog.current_model() else {
            return completions;
        };
        if completions.iter().any(|candidate| candidate == current) {
            return completions;
        }
        if completions.len() == FILE_PICKER_COMPLETION_CAP {
            if let Some(last) = completions.last_mut() {
                *last = current.clone();
            }
        } else {
            completions.push(current.clone());
        }
        completions
    }

    /// Effective selected model row, including current-model anchoring.
    #[must_use]
    fn model_picker_index<C: ModelPickerCatalog>(
        &self,
        editor: &Editor,
        catalog: &C,
        completions: &[ModelId],
    ) -> usize {
        if completions.is_empty() {
            return 0;
        }
        if editor.pickers().model_anchor_current()
            && let Some(current) = catalog.current_model()
            && let Some(index) = completions.iter().position(|candidate| candidate == current)
        {
            return index;
        }
        editor.pickers().model_highlight().row() % completions.len()
    }

    /// Effective first visible model row.
    #[must_use]
    fn model_picker_window_start(&self, editor: &Editor, count: usize, index: usize) -> usize {
        if editor.pickers().model_anchor_current() {
            return Window::scrolled_to(0, count, index, Window::DEFAULT_MAX_PICKER_ROWS).start();
        }
        editor.pickers().model_highlight().window_start()
    }

    fn visible_inline_picker_kind(&self, editor: &Editor) -> Option<InlinePickerKind> {
        if self.surface.prompt_active {
            return None;
        }
        if self.surface.stream_active {
            if self.surface.queue_review_visible {
                return self.has_file_query(editor).then_some(InlinePickerKind::File);
            }
            if self.visible_inline_slash_completion(editor).is_some() || self.visible_slash_query_active(editor) {
                return Some(InlinePickerKind::Slash);
            }
            return None;
        }
        if self.has_model_query(editor) {
            return Some(InlinePickerKind::Model);
        }
        if self.has_file_query(editor) {
            return Some(InlinePickerKind::File);
        }
        if self.visible_inline_skill_completion(editor).is_some() {
            return Some(InlinePickerKind::Skill);
        }
        if self.visible_inline_slash_completion(editor).is_some() || self.visible_slash_query_active(editor) {
            return Some(InlinePickerKind::Slash);
        }
        None
    }

    fn visible_slash_query_active(&self, editor: &Editor) -> bool {
        if self.surface.prompt_active || self.has_file_query(editor) {
            return false;
        }
        self.slash_query_active(editor)
    }

    fn slash_query_active(&self, editor: &Editor) -> bool {
        if editor.pickers().is_inline_picker_dismissed(InlinePickerKind::Slash)
            || editor.pickers().inline_picker_trigger_kind(editor.composer()) != Some(InlinePickerKind::Slash)
        {
            return false;
        }
        if self.surface.stream_active && is_bare_model_command_at_cursor(editor.composer()) {
            return false;
        }
        slash_completion_prefix(self.slash_registry, editor.composer().text()).is_some()
    }

    fn inline_completion_surface_available(&self) -> bool {
        !self.surface.prompt_active && !self.surface.catalog_menu_active && !self.surface.queue_review_visible
    }

    fn inline_suffix_can_render(&self, suffix: &str) -> bool {
        let first_end = TextCursor::new(suffix, 0).next_character().at();
        let first_width = visible_width(&suffix[..first_end]);
        first_end > 0 && first_width > 0 && first_width <= self.surface.available_inline_cells
    }
}

/// Completion facts consumed by footer presentation.
#[derive(Debug)]
pub struct CompletionPresentation<'a> {
    /// Inline ghost text after the cursor.
    pub inline: Option<InlineCompletion<'a>>,
    /// Selectable root slash rows.
    pub slash_count: usize,
    /// Inline model rows.
    pub models: Vec<ModelId>,
    /// Selected inline model row.
    pub model_index: usize,
    /// First visible inline model row.
    pub model_window_start: usize,
}

impl<'catalog> CompletionRuntime<'catalog> {
    /// Projects all synchronous completion facts used by the footer.
    #[must_use]
    pub fn presentation<C: ModelPickerCatalog>(&self, editor: &Editor, catalog: &C) -> CompletionPresentation<'_> {
        let query = editor
            .pickers()
            .active_model_picker_query(editor.composer())
            .filter(|query| query.stage() == ModelPickerStage::Model)
            .map_or("", |query| query.query());
        let models = self.model_picker_completions(editor, catalog, query);
        let model_index = self.model_picker_index(editor, catalog, &models);
        CompletionPresentation {
            inline: self.visible_inline_completion(editor),
            slash_count: self.visible_slash_completion_count(editor),
            model_window_start: self.model_picker_window_start(editor, models.len(), model_index),
            model_index,
            models,
        }
    }
}

/// Session-picker behavior completion routing needs.
///
/// The concrete session runtime owns paging and prefetch. Completion routing
/// only knows that moving a visible row may trigger both, and that a page
/// replacement must bring the selected row back into the visible window.
pub trait SessionPicker {
    /// Whether the picker currently owns the composer surface.
    fn is_active(&self) -> bool;

    /// Number of selectable rows after filtering.
    fn item_count(&self) -> usize;

    /// Moves by one logical step and performs any paging side effects.
    fn move_visible(&mut self, step: MenuStep, visible_items: u16) -> bool;

    /// Places the window at the top.
    fn reset_window_start(&mut self);

    /// Moves the window just far enough to show the selected row.
    fn sync_window_start(&mut self, visible_items: u16);
}

/// Routes a vertical step to an active session picker.
///
/// Streaming keeps the composer for the running turn, so the resume picker
/// cannot move until streaming has stopped.
#[must_use]
pub fn route_session_picker_move(
    picker: &mut impl SessionPicker,
    stream_active: bool,
    step: MenuStep,
    visible_items: u16,
) -> bool {
    if stream_active || !picker.is_active() {
        return false;
    }
    picker.move_visible(step, visible_items)
}

/// Repairs a session picker's window after its result page changes.
pub fn sync_session_picker_window_start(picker: &mut impl SessionPicker, visible_items: u16) {
    if !picker.is_active() || picker.item_count() == 0 {
        picker.reset_window_start();
        return;
    }
    picker.sync_window_start(visible_items);
}

/// Moves a completion highlight, scrolling within the rows the picker paints.
fn navigate_picker_options_within(highlight: &mut Highlight, count: usize, step: MenuStep, visible_rows: u16) {
    let Some(next) = step.wrapping_from(highlight.row(), count) else {
        return;
    };
    let window = Window::scrolled_to(highlight.window_start(), count, next, visible_rows);
    highlight.select(next);
    highlight.scroll_to(window.start());
}

#[cfg(test)]
mod tests;
