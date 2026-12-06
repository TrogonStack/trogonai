//! Completion coordination at the boundary between input and application state.

use trogonai_harness_commands::{
    SlashRegistry, arg_completion_anchor, first_slash_completion, nth_slash_completion, slash_completion_count,
    slash_completion_prefix,
};
use trogonai_harness_gateway::Capabilities;
use trogonai_harness_host::Tracer;
use trogonai_harness_input::{
    Editor, Highlight, ImageBlocks, InlinePickerKind, MODEL_PICKER_FAST_OPTIONS, ModelPickerStage, PickerPolicy,
    ReplacedRangeNotInText, WriteOutcome, is_bare_model_command_at_cursor, is_file_picker_terminator, matching_labels,
    skill_token_inserted_len,
};
use trogonai_harness_skills::{MenuView, Skill, SourceFilter, display_source, first_name_completion};
use trogonai_harness_text::{PickerPath, TextCursor, visible_width};
use trogonai_harness_types::{MenuStep, ModelId, ReasoningEffort, Span, Window};
use trogonai_harness_workspace::{CandidateKind, FileCompletion, PathUnavailableError, WorkspaceRuntime};

use crate::input_submit_runtime::SlashPicker;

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
pub enum CompletionCandidate<'a> {
    /// A registered slash command.
    Slash(&'static str),
    /// A skill invocation, ranked after matching commands.
    Skill(&'a Skill),
}

/// Catalog facts consumed by the three-stage `/model` picker.
///
/// The catalog remains owned by the agent layer. Completion only needs its
/// filtered identifiers and already-resolved capabilities, which keeps the
/// interactive input crate independent of the concrete cache.
pub trait ModelPickerCatalog {
    /// Up to `limit` model identifiers matching `query`, in presentation order.
    fn model_completions(&self, query: &str, limit: usize) -> Vec<ModelId>;

    /// The model currently selected for new turns.
    fn current_model(&self) -> Option<&ModelId>;

    /// Whether an empty picker is waiting for its first catalog snapshot.
    fn is_loading(&self) -> bool;

    /// Capabilities currently known for `model`.
    fn capabilities(&self, model: &ModelId) -> Capabilities;
}

/// Application effects performed when a model-picker flow commits.
pub trait ModelPickerHost {
    /// Error returned while changing live and persisted preferences.
    type Error;

    /// Current effort, used for models with no effort choice.
    fn current_effort(&self) -> ReasoningEffort;

    /// Current fast-mode value, used when a model has no speed choice.
    fn current_fast_mode(&self) -> bool;

    /// Applies one completed picker choice.
    fn select_model(&mut self, model: ModelId, effort: ReasoningEffort, fast_mode: bool) -> Result<(), Self::Error>;

    /// Requests the footer projection after picker state changes.
    fn request_footer_render(&mut self);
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
    pub fn has_model_query(&self, editor: &Editor) -> bool {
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
    pub fn slash_completion_candidates(&self, editor: &Editor) -> Vec<CompletionCandidate<'catalog>> {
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
    pub fn slash_completion_candidate_count(&self, editor: &Editor) -> usize {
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
    pub fn visible_slash_completion_count(&self, editor: &Editor) -> usize {
        if !self.visible_slash_query_active(editor) {
            return 0;
        }
        self.slash_completion_candidate_count(editor)
    }

    /// Projects completion ownership into the submission classifier.
    #[must_use]
    pub fn slash_picker_submission(&self, editor: &Editor) -> SlashPicker {
        if editor.pickers().inline_picker_trigger_kind(editor.composer()) != Some(InlinePickerKind::Slash) {
            return SlashPicker::NotTriggered;
        }
        if editor.pickers().is_inline_picker_dismissed(InlinePickerKind::Slash) {
            return SlashPicker::Dismissed;
        }
        SlashPicker::Active {
            candidate_count: self.slash_completion_count(editor),
            visible_completion_count: self.visible_slash_completion_count(editor),
            selected_index: editor.pickers().slash_highlight().row(),
        }
    }

    /// The visible skill-name suffix after the cursor.
    #[must_use]
    pub fn visible_inline_skill_completion(&self, editor: &Editor) -> Option<InlineSkillCompletion<'catalog>> {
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
    pub fn visible_inline_slash_completion(&self, editor: &Editor) -> Option<InlineSlashCompletion<'static>> {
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
    pub fn visible_inline_completion(&self, editor: &Editor) -> Option<InlineCompletion<'_>> {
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

    /// Accepts the visible inline slash or skill completion.
    ///
    /// # Errors
    ///
    /// Returns [`ReplacedRangeNotInText`] if the skill query ceased to describe
    /// the editor between observation and replacement.
    pub fn autocomplete_inline_completion(
        &self,
        editor: &mut Editor,
        tracer: &Tracer,
        max_input_len: usize,
    ) -> Result<CompletionAcceptance, ReplacedRangeNotInText> {
        let Some(completion) = self.visible_inline_completion(editor) else {
            return Ok(CompletionAcceptance::Inactive);
        };
        match completion {
            InlineCompletion::Slash(completion) => {
                if editor.insert_within(tracer, completion.suffix, max_input_len, PickerPolicy::Preserve) {
                    Ok(CompletionAcceptance::Accepted)
                } else {
                    Ok(CompletionAcceptance::LimitExceeded)
                }
            }
            InlineCompletion::Skill(completion) => {
                let name = completion.skill.name().as_str();
                let inserted_len = skill_token_inserted_len(editor.composer().text(), completion.replace_end, name);
                let replaced = Span::new(completion.replace_start, completion.replace_end)
                    .expect("an active skill query is forward");
                if !editor.can_replace_range(replaced, inserted_len, max_input_len) {
                    return Ok(CompletionAcceptance::LimitExceeded);
                }
                editor.bind_skill_token(
                    tracer,
                    replaced,
                    name,
                    completion.skill.path(),
                    display_source(self.skills, completion.skill),
                )?;
                editor.pickers_mut().reset_inline_picker_episode();
                Ok(CompletionAcceptance::Accepted)
            }
        }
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
    pub async fn autocomplete_file_picker_selection(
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
    pub fn model_picker_completions<C: ModelPickerCatalog>(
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
    pub fn model_picker_index<C: ModelPickerCatalog>(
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
    pub fn model_picker_window_start(&self, editor: &Editor, count: usize, index: usize) -> usize {
        if editor.pickers().model_anchor_current() {
            return Window::scrolled_to(0, count, index, Window::DEFAULT_MAX_PICKER_ROWS).start();
        }
        editor.pickers().model_highlight().window_start()
    }

    /// Handles Enter while the inline model picker owns the composer.
    ///
    /// # Errors
    ///
    /// Returns the model host's error if committing a complete choice fails.
    pub fn submit_model_picker<C: ModelPickerCatalog, H: ModelPickerHost>(
        &self,
        editor: &mut Editor,
        tracer: &Tracer,
        catalog: &C,
        host: &mut H,
    ) -> Result<bool, H::Error> {
        match editor.pickers().stage() {
            ModelPickerStage::Model => {
                if catalog.is_loading() {
                    let Some(query) = editor.pickers().active_model_picker_query(editor.composer()) else {
                        return Ok(false);
                    };
                    if !trim_picker_query(query.query()).is_empty() {
                        return Ok(false);
                    }
                    host.request_footer_render();
                    return Ok(true);
                }
                let Some(model) = self.selected_model_completion(editor, catalog) else {
                    return Ok(false);
                };
                self.begin_or_commit_model_picker_options(editor, tracer, catalog, host, model)?;
                Ok(true)
            }
            ModelPickerStage::Effort => {
                if !editor.pickers().has_pending_model_picker_selection() {
                    return Ok(false);
                }
                let model = editor.pickers().pending_model().to_owned();
                let Ok(model_id) = ModelId::new(&model) else {
                    return Ok(false);
                };
                let Some(effort) = self.selected_effort_completion(editor, catalog) else {
                    host.request_footer_render();
                    return Ok(true);
                };
                let capabilities = catalog.capabilities(&model_id);
                if capabilities.features().fast_mode {
                    let effort_index = capabilities.reasoning().selected_index(&effort);
                    editor.rewrite(tracer, &format!("/model {model} {} ", effort.label()));
                    editor
                        .pickers_mut()
                        .begin_model_picker_flow(&model, effort_index, true, ModelPickerStage::Fast);
                } else {
                    host.select_model(model_id, effort, host.current_fast_mode())?;
                    editor.rewrite(tracer, "");
                }
                host.request_footer_render();
                Ok(true)
            }
            ModelPickerStage::Fast => {
                if !editor.pickers().has_pending_model_picker_selection() {
                    return Ok(false);
                }
                let model = editor.pickers().pending_model().to_owned();
                let Ok(model_id) = ModelId::new(&model) else {
                    return Ok(false);
                };
                let capabilities = catalog.capabilities(&model_id);
                let effort = capabilities
                    .reasoning()
                    .option_at(editor.pickers().selected_model_picker_effort_index());
                let Some(fast_mode) = self.selected_fast_completion(editor) else {
                    host.request_footer_render();
                    return Ok(true);
                };
                host.select_model(model_id, effort, fast_mode)?;
                editor.rewrite(tracer, "");
                host.request_footer_render();
                Ok(true)
            }
        }
    }

    /// Opens `/model` anchored to the currently selected model.
    pub fn open_current_model_picker<H: ModelPickerHost>(&self, editor: &mut Editor, tracer: &Tracer, host: &mut H) {
        editor.rewrite(tracer, "/model ");
        editor.pickers_mut().anchor_model_picker_to_current();
        host.request_footer_render();
    }

    fn selected_model_completion<C: ModelPickerCatalog>(&self, editor: &Editor, catalog: &C) -> Option<ModelId> {
        let query = editor.pickers().active_model_picker_query(editor.composer())?;
        if query.stage() != ModelPickerStage::Model {
            return None;
        }
        if let Some(model) = self.exact_model_completion(editor, catalog, query.query()) {
            return Some(model);
        }
        let completions = self.model_picker_completions(editor, catalog, query.query());
        let index = self.model_picker_index(editor, catalog, &completions);
        completions.get(index).cloned()
    }

    fn exact_model_completion<C: ModelPickerCatalog>(
        &self,
        editor: &Editor,
        catalog: &C,
        raw_query: &str,
    ) -> Option<ModelId> {
        let query = trim_picker_query(raw_query);
        if query.is_empty() {
            return None;
        }
        self.model_picker_completions(editor, catalog, query)
            .into_iter()
            .find(|candidate| candidate.as_str().eq_ignore_ascii_case(query))
    }

    fn effort_completion_values<C: ModelPickerCatalog>(
        &self,
        editor: &Editor,
        catalog: &C,
        query: &str,
    ) -> Vec<ReasoningEffort> {
        let Ok(model) = ModelId::new(editor.pickers().pending_model()) else {
            return Vec::new();
        };
        let query = trim_picker_query(query);
        catalog
            .capabilities(&model)
            .reasoning()
            .options()
            .into_iter()
            .filter(|effort| query.is_empty() || contains_ignore_ascii_case(effort.display_label(), query))
            .collect()
    }

    fn exact_effort_completion<C: ModelPickerCatalog>(
        &self,
        editor: &Editor,
        catalog: &C,
        raw_query: &str,
    ) -> Option<ReasoningEffort> {
        let query = trim_picker_query(raw_query);
        let parsed: ReasoningEffort = query.parse().ok()?;
        self.effort_completion_values(editor, catalog, "")
            .contains(&parsed)
            .then_some(parsed)
    }

    fn selected_effort_completion<C: ModelPickerCatalog>(
        &self,
        editor: &Editor,
        catalog: &C,
    ) -> Option<ReasoningEffort> {
        let query = editor.pickers().active_model_picker_query(editor.composer())?;
        if query.stage() != ModelPickerStage::Effort {
            return None;
        }
        if let Some(exact) = self.exact_effort_completion(editor, catalog, query.query()) {
            return Some(exact);
        }
        let values = self.effort_completion_values(editor, catalog, query.query());
        if values.is_empty() {
            return None;
        }
        let index = editor.pickers().effort_highlight().row() % values.len();
        values.get(index).cloned()
    }

    fn selected_fast_completion(&self, editor: &Editor) -> Option<bool> {
        let query = editor.pickers().active_model_picker_query(editor.composer())?;
        if query.stage() != ModelPickerStage::Fast {
            return None;
        }
        let query = trim_picker_query(query.query());
        if let Some(exact) = exact_fast_completion(query) {
            return Some(exact);
        }
        let labels: Vec<_> = matching_labels(query, MODEL_PICKER_FAST_OPTIONS).collect();
        let label = labels.get(editor.pickers().fast_highlight().row() % labels.len())?;
        Some(*label == MODEL_PICKER_FAST_OPTIONS[1])
    }

    fn begin_model_picker_options_without_commit<C: ModelPickerCatalog>(
        &self,
        editor: &mut Editor,
        tracer: &Tracer,
        catalog: &C,
        model: &ModelId,
    ) {
        let capabilities = catalog.capabilities(model);
        let efforts = capabilities.reasoning().options();
        let supports_fast = capabilities.features().fast_mode;
        if efforts.is_empty() && !supports_fast {
            return;
        }
        let stage = if efforts.is_empty() {
            ModelPickerStage::Fast
        } else {
            ModelPickerStage::Effort
        };
        editor.rewrite(tracer, &format!("/model {} ", model.as_str()));
        editor.pickers_mut().begin_model_picker_flow(
            model.as_str(),
            capabilities.reasoning().selected_index(&ReasoningEffort::Auto),
            supports_fast,
            stage,
        );
    }

    fn begin_or_commit_model_picker_options<C: ModelPickerCatalog, H: ModelPickerHost>(
        &self,
        editor: &mut Editor,
        tracer: &Tracer,
        catalog: &C,
        host: &mut H,
        model: ModelId,
    ) -> Result<(), H::Error> {
        let capabilities = catalog.capabilities(&model);
        if capabilities.reasoning().options().is_empty() && !capabilities.features().fast_mode {
            host.select_model(model, host.current_effort(), host.current_fast_mode())?;
            editor.rewrite(tracer, "");
        } else {
            self.begin_model_picker_options_without_commit(editor, tracer, catalog, &model);
        }
        host.request_footer_render();
        Ok(())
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

/// Vertical direction at the application routing boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerticalDirection {
    /// Toward earlier visual rows or prompts.
    Up,
    /// Toward later visual rows or prompts.
    Down,
}

impl VerticalDirection {
    const fn menu_step(self) -> MenuStep {
        match self {
            Self::Up => MenuStep::Previous,
            Self::Down => MenuStep::Next,
        }
    }
}

/// Application coordination needed by vertical input routing.
///
/// Menu projection and terminal row measurement remain in their owning
/// crates. This contract carries their answered budgets and side effects into
/// completion routing without making `trogonai-harness-interaction` depend on a renderer.
pub trait CompletionRoutingHost {
    /// Error returned while recalling prompt history.
    type Error;

    /// Stops preserving a preferred visual column.
    fn reset_vertical_navigation(&mut self);

    /// Routes one signed movement through the settings catalog.
    fn route_settings_menu(&mut self, delta: i32) -> bool;

    /// Routes one signed movement through the help catalog.
    fn route_help_menu(&mut self, delta: i32) -> bool;

    /// Routes one signed movement through the full model catalog.
    fn route_model_menu(&mut self, delta: i32) -> bool;

    /// Routes one signed movement through authentication choices.
    fn route_auth_picker(&mut self, delta: i32) -> bool;

    /// Routes one signed movement through the skills catalog.
    fn route_skills_menu(&mut self, delta: i32) -> bool;

    /// Routes one signed movement through resumable sessions.
    fn route_session_picker(&mut self, delta: i32) -> bool;

    /// Routes one signed movement through file completion.
    fn route_file_picker(&mut self, delta: i32) -> bool;

    /// Whether model completion owns movement even if streaming suppresses it.
    fn has_model_query(&self) -> bool;

    /// Moves the active inline model stage.
    fn move_model_picker(&mut self, delta: i32);

    /// Whether a streaming bare `/model` consumes arrows without moving a row.
    fn streaming_bare_model_command(&self) -> bool;

    /// Routes one signed movement through visible slash completion.
    fn route_slash_completion(&mut self, delta: i32) -> bool;

    /// Whether prompt history is already being traversed.
    fn prompt_history_active(&self) -> bool;

    /// Current composer cursor byte offset.
    fn composer_cursor(&self) -> usize;

    /// Current composer byte length.
    fn composer_len(&self) -> usize;

    /// Moves to the start of the draft.
    fn move_to_draft_start(&mut self);

    /// Moves to the end of the draft.
    fn move_to_draft_end(&mut self);

    /// Recalls one older or newer prompt.
    fn navigate_prompt_history(&mut self, step: MenuStep) -> Result<(), Self::Error>;
}

/// Routes non-slash picker movement to the active owner.
#[must_use]
pub fn route_non_slash_picker_move(host: &mut impl CompletionRoutingHost, delta: i32) -> bool {
    if host.route_settings_menu(delta)
        || host.route_help_menu(delta)
        || host.route_model_menu(delta)
        || host.route_auth_picker(delta)
        || host.route_skills_menu(delta)
        || host.route_session_picker(delta)
        || host.route_file_picker(delta)
    {
        return true;
    }
    if host.has_model_query() {
        host.move_model_picker(delta);
        return true;
    }
    host.streaming_bare_model_command()
}

/// Routes modified Up/Down between menus, line boundaries, and history.
///
/// # Errors
///
/// Returns the host's prompt-history recall error.
pub fn route_modified_history<H: CompletionRoutingHost>(
    host: &mut H,
    direction: VerticalDirection,
) -> Result<(), H::Error> {
    host.reset_vertical_navigation();
    let delta = match direction {
        VerticalDirection::Up => -1,
        VerticalDirection::Down => 1,
    };
    if route_non_slash_picker_move(host, delta) || host.route_slash_completion(delta) {
        return Ok(());
    }
    route_history_boundary(host, direction)
}

fn route_history_boundary<H: CompletionRoutingHost>(
    host: &mut H,
    direction: VerticalDirection,
) -> Result<(), H::Error> {
    if host.prompt_history_active() {
        return host.navigate_prompt_history(direction.menu_step());
    }
    match direction {
        VerticalDirection::Up if host.composer_cursor() > 0 => host.move_to_draft_start(),
        VerticalDirection::Up => return host.navigate_prompt_history(MenuStep::Previous),
        VerticalDirection::Down if host.composer_cursor() < host.composer_len() => {
            host.move_to_draft_end();
        }
        VerticalDirection::Down => return host.navigate_prompt_history(MenuStep::Next),
    }
    Ok(())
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

fn trim_picker_query(query: &str) -> &str {
    query.trim_matches([' ', '\t'])
}

fn exact_fast_completion(query: &str) -> Option<bool> {
    if query.eq_ignore_ascii_case(MODEL_PICKER_FAST_OPTIONS[0]) {
        return Some(false);
    }
    if query.eq_ignore_ascii_case(MODEL_PICKER_FAST_OPTIONS[1]) {
        return Some(true);
    }
    None
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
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

/// Moves a completion highlight by one row, wrapping at both ends.
///
/// This is `navigatePickerOptions` with the signed delta replaced by the two
/// directions its callers actually pass.
pub fn navigate_picker_options(highlight: &mut Highlight, count: usize, step: MenuStep) {
    navigate_picker_options_within(highlight, count, step, Window::DEFAULT_MAX_PICKER_ROWS);
}

/// Moves a completion highlight, scrolling within the rows the picker paints.
pub fn navigate_picker_options_within(highlight: &mut Highlight, count: usize, step: MenuStep, visible_rows: u16) {
    let Some(next) = step.wrapping_from(highlight.row(), count) else {
        return;
    };
    let window = Window::scrolled_to(highlight.window_start(), count, next, visible_rows);
    highlight.select(next);
    highlight.scroll_to(window.start());
}

#[cfg(test)]
mod tests;
