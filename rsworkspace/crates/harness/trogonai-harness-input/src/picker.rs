//! Which picker a half-typed line is asking for, and where in its list we are.
//!
//! Two rules hold the four apart. A `/model ` line is a model query first and
//! never a file reference, so a path typed after it completes models rather
//! than files. And a picker the person dismissed stays dismissed until the
//! text stops asking for that same picker, which is why the trigger kind is
//! computed without regard to dismissal: the dismissal is only allowed to
//! expire once the thing it was aimed at is gone.

use trogonai_harness_text::Composer;
use trogonai_harness_text::menu_query::{Field, Query, filter_floor};

use crate::constants::MODEL_COMMAND_PREFIX;
pub use crate::constants::{LOGIN_PREFIX, MODEL_PICKER_FAST_OPTIONS, PROVIDER_PICKER_PREFIXES, PROVIDER_PREFIX};

/// The word the model picker is asking for.
///
/// `/model` is three questions in one line: which model, then how hard it
/// should think, then whether to answer fast. The stage says which of the
/// three the text after the command is currently naming.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ModelPickerStage {
    /// Naming the model.
    #[default]
    Model,
    /// Naming the reasoning effort.
    Effort,
    /// Naming whether to answer fast.
    Fast,
}

/// Which column of the provider picker is being completed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ProviderPickerStage {
    /// Choosing a provider.
    #[default]
    Provider,
    /// Choosing how to authenticate.
    Method,
    /// Choosing a Vercel team.
    Team,
    /// Choosing a detected key or a new key.
    KeySource,
    /// Entering a new API key.
    ApiKey,
}

/// Which picker some unfinished text is asking for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InlinePickerKind {
    /// A slash command.
    Slash,
    /// A model, an effort or a speed.
    Model,
    /// A provider, an auth method, a team, or a key.
    Provider,
    /// A path in the workspace.
    File,
    /// A skill.
    Skill,
}

/// Why a picker stays closed after the text still looks like it wants one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum InlinePickerSuppression {
    /// The person closed this picker and it stays closed until the trigger changes.
    DismissedUntilTriggerChange(InlinePickerKind),
    /// A slash command was recalled from history and stays closed until the next edit.
    HistorySlashRecallUntilEdit,
}

impl InlinePickerSuppression {
    const fn kind(self) -> InlinePickerKind {
        match self {
            Self::DismissedUntilTriggerChange(kind) => kind,
            Self::HistorySlashRecallUntilEdit => InlinePickerKind::Slash,
        }
    }
}

/// What the model picker is being asked, and where in the text it was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ModelPickerQuery<'text> {
    stage: ModelPickerStage,
    query: &'text str,
    token_start: usize,
}

/// What the provider picker is being asked, and which spelling opened it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProviderPickerQuery<'text> {
    stage: ProviderPickerStage,
    prefix: &'text str,
    query: &'text str,
    token_start: usize,
}

impl<'text> ProviderPickerQuery<'text> {
    /// Which column is being completed.
    #[must_use]
    pub const fn stage(&self) -> ProviderPickerStage {
        self.stage
    }

    /// The `/provider ` or `/login ` the person typed, kept verbatim.
    #[must_use]
    pub const fn prefix(&self) -> &'text str {
        self.prefix
    }

    /// The text between the column's word boundary and the end of the line.
    #[must_use]
    pub const fn query(&self) -> &'text str {
        self.query
    }

    /// Byte offset where [`Self::query`] begins in the composer text.
    #[must_use]
    pub const fn token_start(&self) -> usize {
        self.token_start
    }
}

impl<'text> ModelPickerQuery<'text> {
    /// Which of the three questions is being answered.
    #[must_use]
    pub const fn stage(&self) -> ModelPickerStage {
        self.stage
    }

    /// The text between the stage's word boundary and the end of the line.
    #[must_use]
    pub const fn query(&self) -> &'text str {
        self.query
    }

    /// Byte offset where [`Self::query`] begins in the composer text.
    #[must_use]
    pub const fn token_start(&self) -> usize {
        self.token_start
    }
}

/// A path being typed after an `@`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FilePickerQuery<'text> {
    query: &'text str,
    at_offset: usize,
    token_start: usize,
    quoted: bool,
}

impl<'text> FilePickerQuery<'text> {
    /// Bytes between the `@` and the cursor, without the leading `@`.
    #[must_use]
    pub const fn query(&self) -> &'text str {
        self.query
    }

    /// Byte offset of the `@` in the composer text.
    #[must_use]
    pub const fn at_offset(&self) -> usize {
        self.at_offset
    }

    /// Byte offset where [`Self::query`] begins.
    #[must_use]
    pub const fn token_start(&self) -> usize {
        self.token_start
    }

    /// Whether the query opened with `@"` and so stays open across spaces.
    #[must_use]
    pub const fn is_quoted(&self) -> bool {
        self.quoted
    }
}

/// A skill being named after a `$`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InlineSkillQuery<'text> {
    query: &'text str,
    dollar_offset: usize,
    token_start: usize,
}

impl<'text> InlineSkillQuery<'text> {
    /// Bytes between the `$` and the cursor, without the leading `$`.
    #[must_use]
    pub const fn query(&self) -> &'text str {
        self.query
    }

    /// Byte offset of the `$` in the composer text.
    #[must_use]
    pub const fn dollar_offset(&self) -> usize {
        self.dollar_offset
    }

    /// Byte offset where [`Self::query`] begins.
    #[must_use]
    pub const fn token_start(&self) -> usize {
        self.token_start
    }
}

/// A slash command being typed somewhere other than the start of the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InlineSlashQuery<'text> {
    prefix: &'text str,
}

impl<'text> InlineSlashQuery<'text> {
    /// The command through the cursor, leading `/` included.
    #[must_use]
    pub const fn prefix(&self) -> &'text str {
        self.prefix
    }
}

/// Which row of a picker's list is highlighted, and where its window starts.
///
/// They are one value here so that a caller cannot reset half of a picker and leave the
/// highlight scrolled out of the window that is supposed to contain it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Highlight {
    row: usize,
    window_start: usize,
}

impl Highlight {
    /// A highlight on `row`, with the window opening at `window_start`.
    #[must_use]
    pub const fn new(row: usize, window_start: usize) -> Self {
        Self { row, window_start }
    }

    /// Which row is highlighted.
    #[must_use]
    pub const fn row(self) -> usize {
        self.row
    }

    /// Which row the visible window begins at.
    #[must_use]
    pub const fn window_start(self) -> usize {
        self.window_start
    }

    /// Highlights `row`, leaving the window where it is.
    pub const fn select(&mut self, row: usize) {
        self.row = row;
    }

    /// Opens the window at `window_start`, leaving the highlight where it is.
    pub const fn scroll_to(&mut self, window_start: usize) {
        self.window_start = window_start;
    }

    /// Back to the first row, with the window at the top of the list.
    pub const fn reset(&mut self) {
        *self = Self::new(0, 0);
    }
}

/// Every picker's place in its own list, and what the person dismissed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pickers {
    slash: Highlight,
    model: Highlight,
    effort: Highlight,
    fast: Highlight,
    provider: Highlight,
    method: Highlight,
    team: Highlight,
    key_source: Highlight,
    file: Highlight,
    suppression: Option<InlinePickerSuppression>,
    stage: ModelPickerStage,
    pending_model: String,
    model_anchor_current: bool,
    provider_stage: ProviderPickerStage,
    pending_provider: String,
    pending_provider_method: String,
    file_picker_episode_seen: bool,
}

impl Pickers {
    /// No picker open, nothing dismissed, every list at its first row.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Where the slash command list is.
    #[must_use]
    pub const fn slash_highlight(&self) -> Highlight {
        self.slash
    }

    /// Where the slash command list is, to move it.
    pub const fn slash_highlight_mut(&mut self) -> &mut Highlight {
        &mut self.slash
    }

    /// Where the model list is.
    #[must_use]
    pub const fn model_highlight(&self) -> Highlight {
        self.model
    }

    /// Where the model list is, to move it.
    pub const fn model_highlight_mut(&mut self) -> &mut Highlight {
        &mut self.model
    }

    /// Where the effort list is.
    #[must_use]
    pub const fn effort_highlight(&self) -> Highlight {
        self.effort
    }

    /// Where the effort list is, to move it.
    pub const fn effort_highlight_mut(&mut self) -> &mut Highlight {
        &mut self.effort
    }

    /// Where the normal-or-fast list is.
    #[must_use]
    pub const fn fast_highlight(&self) -> Highlight {
        self.fast
    }

    /// Where the normal-or-fast list is, to move it.
    pub const fn fast_highlight_mut(&mut self) -> &mut Highlight {
        &mut self.fast
    }

    /// Where one of the provider picker's list columns is.
    #[must_use]
    pub const fn provider_highlight(&self, stage: ProviderPickerStage) -> Option<Highlight> {
        match stage {
            ProviderPickerStage::Provider => Some(self.provider),
            ProviderPickerStage::Method => Some(self.method),
            ProviderPickerStage::Team => Some(self.team),
            ProviderPickerStage::KeySource => Some(self.key_source),
            ProviderPickerStage::ApiKey => None,
        }
    }

    /// Where one of the provider picker's list columns is, to move it.
    pub const fn provider_highlight_mut(&mut self, stage: ProviderPickerStage) -> Option<&mut Highlight> {
        match stage {
            ProviderPickerStage::Provider => Some(&mut self.provider),
            ProviderPickerStage::Method => Some(&mut self.method),
            ProviderPickerStage::Team => Some(&mut self.team),
            ProviderPickerStage::KeySource => Some(&mut self.key_source),
            ProviderPickerStage::ApiKey => None,
        }
    }

    /// Where the file list is.
    #[must_use]
    pub const fn file_highlight(&self) -> Highlight {
        self.file
    }

    /// Where the file list is, to move it.
    pub const fn file_highlight_mut(&mut self) -> &mut Highlight {
        &mut self.file
    }

    /// Which of `/model`'s three questions the picker is on.
    #[must_use]
    pub const fn stage(&self) -> ModelPickerStage {
        self.stage
    }

    /// Which provider picker column is open.
    #[must_use]
    pub const fn provider_stage(&self) -> ProviderPickerStage {
        self.provider_stage
    }

    /// Whether the provider picker has committed a provider.
    #[must_use]
    pub const fn has_pending_provider_picker_selection(&self) -> bool {
        !self.pending_provider.is_empty()
    }

    /// The model chosen in the first stage, which the later stages read back.
    #[must_use]
    pub fn pending_model(&self) -> &str {
        &self.pending_model
    }

    /// Whether a model has been chosen and the flow is past its first stage.
    #[must_use]
    pub const fn has_pending_model_picker_selection(&self) -> bool {
        !self.pending_model.is_empty()
    }

    /// The effort the picker is currently sitting on.
    #[must_use]
    pub const fn selected_model_picker_effort_index(&self) -> usize {
        self.effort.row()
    }

    /// Whether an empty model query should initially highlight the live model.
    #[must_use]
    pub const fn model_anchor_current(&self) -> bool {
        self.model_anchor_current
    }

    /// Makes the next empty model query open on the live model.
    pub const fn anchor_model_picker_to_current(&mut self) {
        self.model_anchor_current = true;
    }

    /// Forgets the slash list's place and any dismissal.
    ///
    /// One episode is one uninterrupted run of the same picker being offered.
    pub const fn reset_inline_picker_episode(&mut self) {
        self.slash.reset();
        self.suppression = None;
    }

    /// Suppresses the picker the text is asking for after a slash recall.
    pub fn reset_inline_picker_for_history_recall(&mut self, composer: &Composer) {
        self.reset_inline_picker_episode();
        self.suppression = suppression_for_history_recall(self.inline_picker_trigger_kind(composer));
    }

    /// Records that the person closed `kind` without choosing from it.
    pub const fn dismiss_inline_picker(&mut self, kind: InlinePickerKind) {
        self.suppression = Some(InlinePickerSuppression::DismissedUntilTriggerChange(kind));
    }

    /// Whether `kind` is the picker that was dismissed.
    #[must_use]
    pub fn is_inline_picker_dismissed(&self, kind: InlinePickerKind) -> bool {
        matches!(
            self.suppression,
            Some(InlinePickerSuppression::DismissedUntilTriggerChange(dismissed))
                if dismissed == kind
        )
    }

    /// Whether `kind` is closed by dismissal or history recall.
    #[must_use]
    pub fn is_inline_picker_suppressed(&self, kind: InlinePickerKind) -> bool {
        self.suppression.is_some_and(|suppression| suppression.kind() == kind)
    }

    /// Lets a dismissal expire once the text stops asking for what was closed.
    ///
    /// Keeping the dismissal while the same picker is still being asked for is
    /// the whole point: without it, the next keystroke of the same token would
    /// reopen the list the person just closed.
    pub fn reconcile_inline_picker_after_edit(&mut self, composer: &Composer) {
        self.slash.reset();
        self.reconcile_provider_picker_after_edit(composer);
        self.suppression = suppression_after_edit(self.suppression, self.inline_picker_trigger_kind(composer));
    }

    fn reconcile_provider_picker_after_edit(&mut self, composer: &Composer) {
        if self.provider_stage == ProviderPickerStage::Provider {
            return;
        }
        if self.raw_provider_picker_query(composer).is_some() {
            return;
        }
        let trimmed = composer.text().trim_start_matches(is_picker_space);
        if provider_picker_prefix_len(trimmed).is_none() {
            return;
        }
        self.clear_provider_picker_flow();
    }

    /// Sends the file list back to its first row.
    pub const fn reset_file_picker(&mut self) {
        self.file.reset();
    }

    /// Whether this is the first time a file picker episode has been seen.
    #[must_use]
    pub const fn note_file_picker_episode(&mut self) -> bool {
        if self.file_picker_episode_seen {
            return false;
        }
        self.file_picker_episode_seen = true;
        true
    }

    /// The path being typed, unless the file picker was dismissed.
    #[must_use]
    pub fn active_file_picker_query<'text>(&self, composer: &'text Composer) -> Option<FilePickerQuery<'text>> {
        if self.is_inline_picker_suppressed(InlinePickerKind::File) {
            return None;
        }
        self.raw_file_picker_query(composer)
    }

    /// What the model picker is being asked, unless it was dismissed.
    #[must_use]
    pub fn active_model_picker_query<'text>(&self, composer: &'text Composer) -> Option<ModelPickerQuery<'text>> {
        if self.is_inline_picker_suppressed(InlinePickerKind::Model) {
            return None;
        }
        self.raw_model_picker_query(composer)
    }

    /// What the provider picker is being asked, unless it was dismissed.
    #[must_use]
    pub fn active_provider_picker_query<'text>(&self, composer: &'text Composer) -> Option<ProviderPickerQuery<'text>> {
        if self.is_inline_picker_dismissed(InlinePickerKind::Provider) {
            return None;
        }
        self.raw_provider_picker_query(composer)
    }

    /// The skill being named, unless the skill picker was dismissed.
    #[must_use]
    pub fn active_inline_skill_query<'text>(&self, composer: &'text Composer) -> Option<InlineSkillQuery<'text>> {
        if self.is_inline_picker_suppressed(InlinePickerKind::Skill) {
            return None;
        }
        find_inline_skill_query(composer.text(), composer.cursor())
    }

    /// The command being typed mid-line, unless the slash picker was dismissed.
    #[must_use]
    pub fn active_inline_slash_query<'text>(&self, composer: &'text Composer) -> Option<InlineSlashQuery<'text>> {
        if self.is_inline_picker_suppressed(InlinePickerKind::Slash) {
            return None;
        }
        find_inline_slash_query(composer.text(), composer.cursor())
    }

    /// Which picker the text is asking for, dismissed or not.
    ///
    /// Dismissal is deliberately not consulted: this is what a dismissal is
    /// compared against to decide whether it has expired.
    #[must_use]
    pub fn inline_picker_trigger_kind(&self, composer: &Composer) -> Option<InlinePickerKind> {
        if self.raw_model_picker_query(composer).is_some() {
            return Some(InlinePickerKind::Model);
        }
        if self.raw_provider_picker_query(composer).is_some() {
            return Some(InlinePickerKind::Provider);
        }
        if self.raw_file_picker_query(composer).is_some() {
            return Some(InlinePickerKind::File);
        }
        let text = composer.text();
        if find_inline_skill_query(text, composer.cursor()).is_some() {
            return Some(InlinePickerKind::Skill);
        }
        if find_inline_slash_query(text, composer.cursor()).is_some() {
            return Some(InlinePickerKind::Slash);
        }
        text.trim_start_matches(is_terminator_char)
            .starts_with('/')
            .then_some(InlinePickerKind::Slash)
    }

    /// Whether the line is a model command, finished or still being typed.
    #[must_use]
    pub fn is_model_shaped_input(&self, composer: &Composer) -> bool {
        is_bare_model_command_at_cursor(composer) || self.raw_model_picker_query(composer).is_some()
    }

    /// Sends the active model stage and provider column to their first rows.
    pub const fn reset_active_completion_index(&mut self) {
        self.reset_active_model_picker();
        self.reset_active_provider_picker();
    }

    const fn reset_active_model_picker(&mut self) {
        match self.stage {
            ModelPickerStage::Model => self.model.reset(),
            ModelPickerStage::Effort => self.effort.reset(),
            ModelPickerStage::Fast => self.fast.reset(),
        }
    }

    const fn reset_active_provider_picker(&mut self) {
        match self.provider_stage {
            ProviderPickerStage::Provider => self.provider.reset(),
            ProviderPickerStage::Method => self.method.reset(),
            ProviderPickerStage::Team => self.team.reset(),
            ProviderPickerStage::KeySource => self.key_source.reset(),
            ProviderPickerStage::ApiKey => {}
        }
    }

    /// Enters `stage` of the model flow with `model` already chosen.
    ///
    /// Passing `&self.pending_model` back in does not compile here, so the copy and the failure
    /// it could not recover from are both gone.
    pub fn begin_model_picker_flow(
        &mut self,
        model: &str,
        effort_index: usize,
        fast_mode: bool,
        stage: ModelPickerStage,
    ) {
        self.pending_model.clear();
        self.pending_model.push_str(model);
        self.stage = stage;
        self.effort = Highlight::new(effort_index, 0);
        self.fast = Highlight::new(usize::from(fast_mode), 0);
    }

    /// Leaves the model flow, forgetting the model and every stage's place.
    pub fn clear_model_picker_flow(&mut self) {
        self.stage = ModelPickerStage::Model;
        self.pending_model.clear();
        self.model_anchor_current = false;
        self.effort.reset();
        self.fast.reset();
        self.model.reset();
    }

    /// Enters a provider picker column with the preceding choices committed.
    pub fn begin_provider_picker_flow(&mut self, provider: &str, method: &str, stage: ProviderPickerStage) {
        self.pending_provider.clear();
        self.pending_provider.push_str(provider);
        self.pending_provider_method.clear();
        self.pending_provider_method.push_str(method);
        self.provider_stage = stage;
        self.reset_active_provider_picker();
    }

    /// Leaves the provider flow, forgetting every choice and column position.
    pub fn clear_provider_picker_flow(&mut self) {
        self.provider_stage = ProviderPickerStage::Provider;
        self.pending_provider.clear();
        self.pending_provider_method.clear();
        self.provider.reset();
        self.method.reset();
        self.team.reset();
        self.key_source.reset();
    }

    fn raw_file_picker_query<'text>(&self, composer: &'text Composer) -> Option<FilePickerQuery<'text>> {
        if self.raw_model_picker_query(composer).is_some() {
            return None;
        }
        if self.raw_provider_picker_query(composer).is_some() {
            return None;
        }
        let command_text = composer.text().trim_start_matches(is_terminator_char);
        if token_matches_at(command_text.as_bytes(), 0, b"/mcp") {
            return None;
        }
        find_file_picker_query(composer.text(), composer.cursor())
    }

    fn raw_provider_picker_query<'text>(&self, composer: &'text Composer) -> Option<ProviderPickerQuery<'text>> {
        let text = composer.text();
        let trim_start = skip_picker_spaces(text, 0);
        let trimmed = text.get(trim_start..)?;
        let prefix_len = provider_picker_prefix_len(trimmed)?;

        if self.provider_stage == ProviderPickerStage::Provider {
            return Some(ProviderPickerQuery {
                stage: ProviderPickerStage::Provider,
                prefix: trimmed.get(..prefix_len)?,
                query: trimmed.get(prefix_len..)?,
                token_start: trim_start + prefix_len,
            });
        }

        let method = match self.provider_stage {
            ProviderPickerStage::Team | ProviderPickerStage::KeySource | ProviderPickerStage::ApiKey => {
                Some(self.pending_provider_method.as_str())
            }
            ProviderPickerStage::Provider | ProviderPickerStage::Method => None,
        };
        let token_start = provider_picker_token_start(trimmed, prefix_len, &self.pending_provider, method)?;
        Some(ProviderPickerQuery {
            stage: self.provider_stage,
            prefix: trimmed.get(..prefix_len)?,
            query: trimmed.get(token_start..)?,
            token_start: trim_start + token_start,
        })
    }

    fn raw_model_picker_query<'text>(&self, composer: &'text Composer) -> Option<ModelPickerQuery<'text>> {
        let text = composer.text();
        let trim_start = skip_picker_spaces(text, 0);
        let trimmed = text.get(trim_start..)?;
        let after_prefix = model_command_argument(trimmed)?;

        match self.stage {
            ModelPickerStage::Model => Some(ModelPickerQuery {
                stage: ModelPickerStage::Model,
                query: after_prefix,
                token_start: trim_start + MODEL_COMMAND_PREFIX.len(),
            }),
            stage => {
                let token_start = model_picker_token_start(trimmed, &self.pending_model, stage)?;
                Some(ModelPickerQuery {
                    stage,
                    query: trimmed.get(token_start..)?,
                    token_start: trim_start + token_start,
                })
            }
        }
    }
}

/// Whether the line is exactly `/model` with the cursor at the end of it.
///
/// This is the moment before the model picker opens: the command is complete,
/// nothing has been typed after it, and the space that would start a query has
/// not been pressed yet.
#[must_use]
pub fn is_bare_model_command_at_cursor(composer: &Composer) -> bool {
    composer.cursor() == composer.len()
        && composer
            .text()
            .trim_start_matches(is_picker_space)
            .eq_ignore_ascii_case("/model")
}

/// The options still worth showing for `query`, in the order they were given.
///
/// Here the caller takes as many as it has room for, which makes the cap the caller's rather
/// than a hidden one.
pub fn matching_labels<'labels>(
    query: &str,
    options: impl IntoIterator<Item = &'labels str>,
) -> impl Iterator<Item = &'labels str> {
    let query = Query::new(query);
    let options: Vec<_> = options.into_iter().collect();
    let floor = filter_floor(options.iter().map(|label| query.rank(&[Field::name(label)])));
    options
        .into_iter()
        .filter(move |label| query.rank(&[Field::name(label)]).is_some_and(|(tier, _)| tier >= floor))
}

/// Compacts `labels` and its parallel `annotations` to the entries matching `query`.
///
/// The two slices stay aligned. An empty query keeps every row.
pub fn filter_annotated_labels(query: &str, labels: &mut [&str], annotations: &mut [&str], count: usize) -> usize {
    let query = Query::new(query);
    let floor = filter_floor(labels[..count].iter().map(|label| query.rank(&[Field::name(label)])));

    let mut kept = 0usize;
    for index in 0..count {
        if query
            .rank(&[Field::name(labels[index])])
            .is_none_or(|(tier, _)| tier < floor)
        {
            continue;
        }
        labels[kept] = labels[index];
        annotations[kept] = annotations[index];
        kept += 1;
    }
    kept
}

fn suppression_for_history_recall(trigger: Option<InlinePickerKind>) -> Option<InlinePickerSuppression> {
    (trigger == Some(InlinePickerKind::Slash)).then_some(InlinePickerSuppression::HistorySlashRecallUntilEdit)
}

fn suppression_after_edit(
    current: Option<InlinePickerSuppression>,
    trigger: Option<InlinePickerKind>,
) -> Option<InlinePickerSuppression> {
    let suppression = current?;
    match suppression {
        InlinePickerSuppression::DismissedUntilTriggerChange(dismissed) => {
            (trigger == Some(dismissed)).then_some(suppression)
        }
        InlinePickerSuppression::HistorySlashRecallUntilEdit => None,
    }
}

fn provider_picker_prefix_len(trimmed: &str) -> Option<usize> {
    PROVIDER_PICKER_PREFIXES
        .iter()
        .find(|prefix| {
            trimmed.len() >= prefix.len() && trimmed.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
        })
        .map(|prefix| prefix.len())
}

fn provider_picker_token_start(
    trimmed: &str,
    prefix_len: usize,
    provider: &str,
    method: Option<&str>,
) -> Option<usize> {
    if provider.is_empty() {
        return None;
    }
    let after_prefix = trimmed.get(prefix_len..)?;
    if !token_matches_at(after_prefix.as_bytes(), 0, provider.as_bytes()) {
        return None;
    }

    let cursor = skip_picker_spaces(trimmed, prefix_len + provider.len());
    let Some(wanted_method) = method else {
        return Some(cursor);
    };
    if wanted_method.is_empty() {
        return None;
    }
    if !token_matches_at(trimmed.as_bytes(), cursor, wanted_method.as_bytes()) {
        return None;
    }
    Some(skip_picker_spaces(trimmed, cursor + wanted_method.len()))
}

fn token_matches_at(bytes: &[u8], start: usize, token: &[u8]) -> bool {
    let Some(rest) = bytes.get(start..) else {
        return false;
    };
    if !rest.starts_with(token) {
        return false;
    }
    let end = start + token.len();
    end == bytes.len() || matches!(bytes.get(end), Some(b' ' | b'\t'))
}

/// Whether `byte` ends the token a file query is being typed into.
#[must_use]
pub const fn is_file_picker_terminator(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

const fn is_terminator_char(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\n' | '\r')
}

const fn is_picker_space(character: char) -> bool {
    matches!(character, ' ' | '\t')
}

/// Whether an `@` sitting after `byte` starts a path rather than continuing a word.
///
/// An address and a decorator are both an `@` inside a word, and neither is a
/// file reference. Opening brackets and quotes count as boundaries because a
/// path is so often typed inside them.
const fn is_file_picker_start_boundary(byte: u8) -> bool {
    is_file_picker_terminator(byte) || matches!(byte, b'(' | b'[' | b'{' | b'<' | b'\'' | b'"' | b'`')
}

fn find_file_picker_query(text: &str, cursor: usize) -> Option<FilePickerQuery<'_>> {
    let scanned = text.get(..cursor)?;
    let bytes = scanned.as_bytes();

    for (at_offset, byte) in scanned.bytes().enumerate().rev() {
        if byte == b'@' {
            if at_offset > 0 && !is_file_picker_start_boundary(bytes[at_offset - 1]) {
                continue;
            }
            let after_at = at_offset + 1;
            let quoted = bytes.get(after_at) == Some(&b'"');
            let token_start = after_at + usize::from(quoted);
            return Some(FilePickerQuery {
                query: text.get(token_start..cursor)?,
                at_offset,
                token_start,
                quoted,
            });
        }
        if is_file_picker_terminator(byte) {
            break;
        }
    }

    // A quoted path holds spaces, so the first pass stops inside one. This pass
    // looks past the spaces for the opening `@"` that keeps the token open.
    for (offset, byte) in scanned.bytes().enumerate().rev() {
        if offset == 0 {
            break;
        }
        if matches!(byte, b'\t' | b'\n' | b'\r') {
            return None;
        }
        if byte == b'"' {
            let at_offset = offset - 1;
            if bytes[at_offset] != b'@' {
                return None;
            }
            if at_offset > 0 && !is_file_picker_start_boundary(bytes[at_offset - 1]) {
                return None;
            }
            let token_start = offset + 1;
            return Some(FilePickerQuery {
                query: text.get(token_start..cursor)?,
                at_offset,
                token_start,
                quoted: true,
            });
        }
    }

    None
}

fn find_inline_skill_query(text: &str, cursor: usize) -> Option<InlineSkillQuery<'_>> {
    if cursor != text.len() {
        return None;
    }
    let token_start = last_token_start(text.as_bytes());
    if token_start == 0 || token_start == cursor || text.as_bytes()[token_start] != b'$' {
        return None;
    }
    let query_start = token_start + 1;
    if query_start == cursor {
        return None;
    }
    Some(InlineSkillQuery {
        query: text.get(query_start..cursor)?,
        dollar_offset: token_start,
        token_start: query_start,
    })
}

fn find_inline_slash_query(text: &str, cursor: usize) -> Option<InlineSlashQuery<'_>> {
    if cursor != text.len() {
        return None;
    }
    let token_start = last_token_start(text.as_bytes());
    if token_start == 0 || token_start + 1 >= cursor || text.as_bytes()[token_start] != b'/' {
        return None;
    }
    if text.get(..token_start)?.trim_matches(is_terminator_char).is_empty() {
        return None;
    }
    Some(InlineSlashQuery {
        prefix: text.get(token_start..cursor)?,
    })
}

/// Where the last whitespace-delimited token of `bytes` begins.
fn last_token_start(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .rposition(|byte| is_file_picker_terminator(*byte))
        .map_or(0, |terminator| terminator + 1)
}

/// The text after `/model `, if that is what `trimmed` begins with.
fn model_command_argument(trimmed: &str) -> Option<&str> {
    let (command, argument) = trimmed.split_at_checked(MODEL_COMMAND_PREFIX.len())?;
    command.eq_ignore_ascii_case(MODEL_COMMAND_PREFIX).then_some(argument)
}

/// Where the word for `stage` begins in a `/model <model> <effort> <fast>` line.
fn model_picker_token_start(trimmed: &str, model: &str, stage: ModelPickerStage) -> Option<usize> {
    let argument = model_command_argument(trimmed)?;
    if model.is_empty() || !argument.starts_with(model) {
        return None;
    }

    let after_model = MODEL_COMMAND_PREFIX.len() + model.len();
    if stage == ModelPickerStage::Effort {
        return Some(skip_picker_spaces(trimmed, after_model));
    }

    let effort_start = skip_picker_spaces(trimmed, after_model);
    if effort_start >= trimmed.len() {
        return None;
    }
    let effort_end = trimmed
        .get(effort_start..)?
        .bytes()
        .position(|byte| matches!(byte, b' ' | b'\t'))
        .map_or(trimmed.len(), |length| effort_start + length);
    Some(skip_picker_spaces(trimmed, effort_end))
}

/// The first offset at or after `start` that is not a space or a tab.
fn skip_picker_spaces(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut index = start;
    while matches!(bytes.get(index), Some(b' ' | b'\t')) {
        index += 1;
    }
    index
}

#[cfg(test)]
mod tests;
