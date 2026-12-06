//! Columnar `/provider` picker behavior.

use trogonai_harness_auth::picker::SourceSet;
use trogonai_harness_auth::provider_catalog::{ProviderEntry, parse as parse_provider_slug};
use trogonai_harness_auth::provider_picker_catalog::{
    self, KeySource, MAX_COLUMN_OPTIONS, MAX_KEY_FIELD_BYTES, Method,
};
use trogonai_harness_auth::teams::TeamSelection;
use trogonai_harness_input::{Editor, Pickers, ProviderPickerQuery, ProviderPickerStage};
use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::list_window::{MenuStep, Window};
use trogonai_harness_types::provider::ProviderId;

use crate::input_completion_runtime::navigate_picker_options;

/// Scratch for one column. Team labels borrow from the auth runtime's team list,
/// so no slice may be kept past the frame or key press that filled the buffer.
#[derive(Debug, Clone)]
pub struct ColumnBuffer {
    labels: Vec<String>,
    annotations: Vec<String>,
    field: [u8; MAX_KEY_FIELD_BYTES],
}

impl Default for ColumnBuffer {
    fn default() -> Self {
        Self {
            labels: Vec::new(),
            annotations: Vec::new(),
            field: [0; MAX_KEY_FIELD_BYTES],
        }
    }
}

impl ColumnBuffer {
    /// An empty column with no stale rows.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How many rows survived filtering.
    #[must_use]
    pub fn count(&self) -> usize {
        self.labels.len()
    }

    /// The label at `index`, if one is there.
    #[must_use]
    pub fn label(&self, index: usize) -> Option<&str> {
        self.labels.get(index).map(String::as_str)
    }

    /// The annotation at `index`, if one is there.
    #[must_use]
    pub fn annotation(&self, index: usize) -> Option<&str> {
        self.annotations.get(index).map(String::as_str)
    }

    fn push_row(&mut self, label: impl Into<String>, annotation: impl Into<String>) {
        if self.labels.len() >= MAX_COLUMN_OPTIONS {
            return;
        }
        self.labels.push(label.into());
        self.annotations.push(annotation.into());
    }

    fn clear(&mut self) {
        self.labels.clear();
        self.annotations.clear();
    }
}

/// Whether the `/provider` picker may run on this surface.
///
/// Hosts without native auth have no picker; WASM refuses at the command layer,
/// but the composer would otherwise still open columns whose leaves cannot run
/// there.
#[must_use]
pub const fn supported(native_auth: bool) -> bool {
    native_auth
}

/// Auth facts consumed while filling provider-picker columns.
pub trait ProviderPickerAuth {
    /// Whether credential inventory refresh is in flight.
    fn source_inventory_refresh_active(&self) -> bool;

    /// The credential source answering inference right now.
    fn credential_source(&self) -> Option<CredentialSource>;

    /// Detected credential sources for the key-source column.
    fn available_sources(&self) -> SourceSet;

    /// How many characters of an inline API key have been typed.
    fn api_key_mask_count(&self) -> usize;

    /// Whether inline API key entry is still active.
    fn api_key_inline_active(&self) -> bool;

    /// Whether an API key save thread is still running.
    fn api_key_save_in_flight(&self) -> bool;

    /// Loaded teams for the team column, if any.
    fn loaded_team_selection(&self) -> Option<&TeamSelection>;
}

/// Active provider selection for annotation and commit decisions.
pub trait ProviderPickerSelection {
    /// The provider currently selected for inference.
    fn active_provider(&self) -> ProviderId;
}

/// What the inline `/provider` picker should do after oauth is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamColumnLoad {
    /// Teams are loaded and ready to render as the next column.
    Ready,
    /// No session yet, so the account has to be connected first.
    NeedsSignIn,
    /// A session exists but its teams could not be listed.
    Unavailable,
    /// Credential preparation failed; no source may be activated.
    Blocked,
}

/// Application effects for committing provider-picker choices.
pub trait ProviderPickerEffects {
    /// Error returned while applying auth or composer changes.
    type Error;

    /// Refreshes detected credential sources before opening the key-source column.
    fn refresh_source_inventory(&mut self) -> Result<(), Self::Error>;

    /// Loads teams for the oauth method column.
    fn load_teams_for_provider_picker(&mut self) -> Result<TeamColumnLoad, Self::Error>;

    /// Starts browser sign-in when oauth needs a session first.
    fn begin_sign_in_for_provider_picker(&mut self) -> Result<(), Self::Error>;

    /// Switches to a detected credential source.
    fn apply_source_choice(&mut self, source: CredentialSource) -> Result<bool, Self::Error>;

    /// Applies a completed provider choice.
    fn apply_provider_choice(&mut self, provider: ProviderId) -> Result<(), Self::Error>;

    /// Applies a team choice by list index.
    fn apply_team_choice(&mut self, index: usize) -> Result<bool, Self::Error>;

    /// Opens inline API key entry under the breadcrumb.
    fn open_api_key_picker_inline(&mut self) -> Result<(), Self::Error>;

    /// Releases a loaded team list held for the picker.
    fn release_loaded_team_selection(&mut self);

    /// Cancels inline API key entry when abandoning the flow.
    fn cancel_inline_api_key_entry(&mut self);

    /// Clears the current composer line.
    fn clear_composer(&mut self);

    /// Replaces the composer with `text`.
    fn replace_composer(&mut self, editor: &mut Editor, text: &str) -> Result<(), Self::Error>;

    /// Requests a footer re-render after picker state changes.
    fn request_footer_render(&mut self);
}

/// Fills one column with its options and their `current` annotations, then
/// narrows both to what the typed query matches.
#[must_use]
pub fn column_options<A: ProviderPickerAuth, S: ProviderPickerSelection>(
    auth: &A,
    selection: &S,
    composer: &trogonai_harness_text::Composer,
    query: ProviderPickerQuery<'_>,
    column: &mut ColumnBuffer,
) -> usize {
    column.clear();
    if auth.source_inventory_refresh_active() {
        column.push_row("checking credentials...", "");
        return column.count();
    }

    let active_provider = selection.active_provider();
    match query.stage() {
        ProviderPickerStage::Provider => {
            let mut slugs = [""; provider_picker_catalog::MAX_PROVIDER_OPTIONS];
            let count = provider_picker_catalog::provider_options(&mut slugs);
            for slug in &slugs[..count] {
                let id = parse_provider_slug(slug).unwrap_or(ProviderId::Gateway);
                let current = id == active_provider && id.authorizes_credential(auth.credential_source());
                column.push_row(*slug, if current { "current" } else { "" });
            }
        }
        ProviderPickerStage::Method => {
            let (pending, _) = committed_tokens(composer, query);
            let Some(provider) = parse_provider_slug(&pending) else {
                return 0;
            };
            let active_source = auth.credential_source();
            for method in provider_picker_catalog::provider_methods(provider) {
                let in_use = provider == active_provider
                    && active_source
                        .is_some_and(|source| provider_picker_catalog::method_matches_source(*method, source));
                column.push_row(
                    provider_picker_catalog::method_slug(*method),
                    if in_use { "current" } else { "" },
                );
            }
        }
        ProviderPickerStage::KeySource => {
            let active = (active_provider == ProviderId::Gateway)
                .then_some(auth.credential_source())
                .flatten();
            for key_source in [KeySource::Env, KeySource::Saved, KeySource::New] {
                let credential = provider_picker_catalog::key_source_credential(key_source);
                let detected = credential.is_none_or(|value| auth.available_sources().contains(value));
                if !detected {
                    continue;
                }
                column.push_row(
                    provider_picker_catalog::key_source_slug(key_source),
                    provider_picker_catalog::key_source_annotation(
                        key_source,
                        credential.is_some_and(|value| Some(value) == active),
                    ),
                );
            }
        }
        ProviderPickerStage::ApiKey => {
            let label = if auth.api_key_save_in_flight() {
                "saving the key...".to_owned()
            } else {
                provider_picker_catalog::write_key_field(&mut column.field, auth.api_key_mask_count()).to_owned()
            };
            column.push_row(label, "");
            return column.count();
        }
        ProviderPickerStage::Team => {
            let Some(selection) = auth.loaded_team_selection() else {
                return 0;
            };
            let oauth_inference_active = active_provider == ProviderId::Gateway
                && auth.credential_source() == Some(CredentialSource::TrogonaiLogin);
            let current = if oauth_inference_active {
                selection.current_team()
            } else {
                None
            };
            for team in selection.teams() {
                if column.count() >= provider_picker_catalog::MAX_TEAM_OPTIONS {
                    break;
                }
                let is_current = current.is_some_and(|slug| slug == team.slug() || slug == team.id());
                column.push_row(team.slug(), if is_current { "current" } else { "" });
            }
        }
    }

    let normalized = query.query().trim_matches(|character| matches!(character, ' ' | '\t'));
    if normalized.is_empty() {
        return column.count();
    }
    let mut kept_labels = Vec::new();
    let mut kept_annotations = Vec::new();
    for index in 0..column.labels.len() {
        if !contains_ignore_case(column.labels[index].as_str(), normalized) {
            continue;
        }
        kept_labels.push(column.labels[index].clone());
        kept_annotations.push(column.annotations[index].clone());
    }
    column.labels = kept_labels;
    column.annotations = kept_annotations;
    column.count()
}

/// Whether the composer currently has an active provider-picker query.
#[must_use]
pub fn has_query(editor: &Editor) -> bool {
    editor
        .pickers()
        .active_provider_picker_query(editor.composer())
        .is_some()
}

/// Moves the highlighted row in the active list column.
pub fn navigate<A: ProviderPickerAuth, S: ProviderPickerSelection>(
    auth: &A,
    selection: &S,
    editor: &mut Editor,
    step: MenuStep,
) {
    if auth.source_inventory_refresh_active() || !has_query(editor) {
        return;
    }
    let Some(query) = editor.pickers().active_provider_picker_query(editor.composer()) else {
        return;
    };
    let stage = query.stage();
    if stage == ProviderPickerStage::ApiKey {
        return;
    }
    let mut column = ColumnBuffer::new();
    let count = column_options(auth, selection, editor.composer(), query, &mut column);
    let Some(highlight) = editor.pickers_mut().provider_highlight_mut(stage) else {
        return;
    };
    navigate_picker_options(highlight, count, step);
}

/// Tab: write the highlighted option into the composer without moving to the
/// next column.
pub fn autocomplete<A: ProviderPickerAuth, S: ProviderPickerSelection, E: ProviderPickerEffects>(
    auth: &A,
    selection: &S,
    editor: &mut Editor,
    effects: &mut E,
) -> Result<(), E::Error> {
    if auth.source_inventory_refresh_active() || !has_query(editor) {
        return Ok(());
    }
    let Some(query) = editor.pickers().active_provider_picker_query(editor.composer()) else {
        return Ok(());
    };
    let stage = query.stage();
    if stage == ProviderPickerStage::ApiKey {
        return Ok(());
    }
    let mut column = ColumnBuffer::new();
    let _ = column_options(auth, selection, editor.composer(), query, &mut column);
    let Some(selected) = selected_label(editor.pickers(), query, &column) else {
        return Ok(());
    };

    let prefix = query.prefix();
    let (provider_slug, method_slug) = committed_tokens(editor.composer(), query);

    match stage {
        ProviderPickerStage::Provider => {
            effects.replace_composer(editor, &format!("{prefix}{selected}"))?;
        }
        ProviderPickerStage::Method => {
            effects.replace_composer(editor, &format!("{prefix}{provider_slug} {selected}"))?;
            editor
                .pickers_mut()
                .begin_provider_picker_flow(&provider_slug, "", ProviderPickerStage::Method);
        }
        ProviderPickerStage::Team | ProviderPickerStage::KeySource => {
            effects.replace_composer(editor, &format!("{prefix}{provider_slug} {method_slug} {selected}"))?;
            editor
                .pickers_mut()
                .begin_provider_picker_flow(&provider_slug, &method_slug, stage);
        }
        ProviderPickerStage::ApiKey => {}
    }
    effects.request_footer_render();
    Ok(())
}

/// Enter: open the next column, or hand the completed choice to the auth runtime.
pub fn submit<A: ProviderPickerAuth, S: ProviderPickerSelection, E: ProviderPickerEffects>(
    auth: &A,
    selection: &S,
    editor: &mut Editor,
    effects: &mut E,
) -> Result<bool, E::Error> {
    if !has_query(editor) {
        return Ok(false);
    }
    if auth.source_inventory_refresh_active() {
        return Ok(true);
    }
    let query = {
        let Some(query) = editor.pickers().active_provider_picker_query(editor.composer()) else {
            return Ok(false);
        };
        let mut column = ColumnBuffer::new();
        let _ = column_options(auth, selection, editor.composer(), query, &mut column);
        let Some(selected) = selected_label(editor.pickers(), query, &column) else {
            return Ok(false);
        };
        SubmitQuery {
            stage: query.stage(),
            prefix: query.prefix().to_owned(),
            committed: committed_tokens(editor.composer(), query),
            selected,
        }
    };

    match query.stage {
        ProviderPickerStage::Provider => {
            let Some(provider) = parse_provider_slug(&query.selected) else {
                return Ok(false);
            };
            if provider_picker_catalog::provider_methods(provider).is_empty() {
                commit_provider(editor, effects, provider)?;
                return Ok(true);
            }
            let slug = ProviderEntry::of(provider)
                .map(|entry| entry.slug)
                .unwrap_or(provider.label());
            effects.replace_composer(editor, &format!("{} {} ", query.prefix, slug))?;
            editor
                .pickers_mut()
                .begin_provider_picker_flow(slug, "", ProviderPickerStage::Method);
            effects.request_footer_render();
            Ok(true)
        }
        ProviderPickerStage::Method => {
            let Some(method) = provider_picker_catalog::parse_method(&query.selected) else {
                return Ok(false);
            };
            effects.refresh_source_inventory()?;
            let (pending_provider, _) = query.committed.clone();
            let provider = parse_provider_slug(&pending_provider).unwrap_or(ProviderId::Gateway);
            if method == Method::ApiKey {
                let has_detected_keys = auth.available_sources().contains(CredentialSource::AiGatewayApiKey)
                    || auth.available_sources().contains(CredentialSource::StoredKey);
                if has_detected_keys {
                    open_key_stage(
                        editor,
                        effects,
                        &query.prefix,
                        &pending_provider,
                        ProviderPickerStage::KeySource,
                    )?;
                } else {
                    open_key_stage(
                        editor,
                        effects,
                        &query.prefix,
                        &pending_provider,
                        ProviderPickerStage::ApiKey,
                    )?;
                }
                return Ok(true);
            }

            let prefix = query.prefix.clone();
            let (provider_slug, _) = query.committed.clone();
            let teams = effects.load_teams_for_provider_picker()?;
            match teams {
                TeamColumnLoad::Ready => {}
                TeamColumnLoad::NeedsSignIn | TeamColumnLoad::Blocked => {
                    if let Some(source) = ambient_oauth_source(auth) {
                        commit_source(editor, effects, selection, source, provider)?;
                        return Ok(true);
                    }
                    if teams == TeamColumnLoad::Blocked {
                        return Ok(true);
                    }
                    editor.pickers_mut().clear_provider_picker_flow();
                    effects.clear_composer();
                    effects.begin_sign_in_for_provider_picker()?;
                    effects.request_footer_render();
                    return Ok(true);
                }
                TeamColumnLoad::Unavailable => {
                    commit_source(editor, effects, selection, CredentialSource::TrogonaiLogin, provider)?;
                    return Ok(true);
                }
            }
            let method_slug = provider_picker_catalog::method_slug(method);
            effects.replace_composer(editor, &format!("{prefix}{provider_slug} {method_slug} "))?;
            editor
                .pickers_mut()
                .begin_provider_picker_flow(&provider_slug, method_slug, ProviderPickerStage::Team);
            select_current_team(auth, editor.pickers_mut());
            effects.request_footer_render();
            Ok(true)
        }
        ProviderPickerStage::KeySource => {
            let Some(key_source) = provider_picker_catalog::parse_key_source(&query.selected) else {
                return Ok(false);
            };
            let (pending_provider_slug, _) = query.committed.clone();
            let pending_provider = parse_provider_slug(&pending_provider_slug).unwrap_or(ProviderId::Gateway);
            if let Some(credential) = provider_picker_catalog::key_source_credential(key_source) {
                commit_source(editor, effects, selection, credential, pending_provider)?;
            } else {
                open_key_stage(
                    editor,
                    effects,
                    &query.prefix,
                    &pending_provider_slug,
                    ProviderPickerStage::ApiKey,
                )?;
            }
            Ok(true)
        }
        ProviderPickerStage::ApiKey => Ok(false),
        ProviderPickerStage::Team => {
            let Some(index) = team_index(auth, &query.selected) else {
                return Ok(false);
            };
            let (pending_provider, _) = query.committed.clone();
            let provider = parse_provider_slug(&pending_provider).unwrap_or(ProviderId::Gateway);
            commit_team(editor, effects, selection, index, provider)?;
            Ok(true)
        }
    }
}

/// Left arrow at the start of a column: reopen the column to its left.
pub fn step_back<A: ProviderPickerAuth, E: ProviderPickerEffects>(
    _auth: &A,
    editor: &mut Editor,
    effects: &mut E,
) -> Result<bool, E::Error> {
    if !has_query(editor) {
        return Ok(false);
    }
    let Some(query) = editor.pickers().active_provider_picker_query(editor.composer()) else {
        return Ok(false);
    };
    if query.stage() == ProviderPickerStage::Provider {
        return Ok(false);
    }

    let stage = query.stage();
    let prefix = query.prefix().to_owned();
    let committed = committed_tokens(editor.composer(), query);

    match stage {
        ProviderPickerStage::Provider => return Ok(false),
        ProviderPickerStage::ApiKey => return Ok(false),
        ProviderPickerStage::Method => {
            let (provider_slug, _) = committed;
            effects.replace_composer(editor, &prefix)?;
            editor.pickers_mut().clear_provider_picker_flow();
            sync_provider_selection(editor.pickers_mut(), &provider_slug);
        }
        ProviderPickerStage::Team | ProviderPickerStage::KeySource => {
            let (provider_slug, method_slug) = committed;
            effects.replace_composer(editor, &format!("{prefix}{provider_slug} "))?;
            editor
                .pickers_mut()
                .begin_provider_picker_flow(&provider_slug, "", ProviderPickerStage::Method);
            sync_method_selection(editor.pickers_mut(), &provider_slug, &method_slug);
        }
    }
    effects.request_footer_render();
    Ok(true)
}

/// Releases picker-owned auth state when the flow ends.
pub fn abandon<A: ProviderPickerAuth, E: ProviderPickerEffects>(auth: &A, editor: &mut Editor, effects: &mut E) {
    let _ = auth;
    effects.release_loaded_team_selection();
    if editor.pickers().provider_stage() == ProviderPickerStage::Provider {
        return;
    }
    effects.cancel_inline_api_key_entry();
    editor.pickers_mut().clear_provider_picker_flow();
}

struct SubmitQuery {
    stage: ProviderPickerStage,
    prefix: String,
    committed: (String, String),
    selected: String,
}

/// Exact token match for space-to-advance, ignoring case and surrounding tabs.
#[must_use]
pub fn exact_label(raw_query: &str, column: &ColumnBuffer) -> Option<String> {
    let query = raw_query.trim_matches(|c| matches!(c, ' ' | '\t'));
    if query.is_empty() {
        return None;
    }
    for index in 0..column.count() {
        let candidate = column.label(index)?;
        if candidate.eq_ignore_ascii_case(query) {
            return Some(candidate.to_owned());
        }
    }
    None
}

fn selected_label(pickers: &Pickers, query: ProviderPickerQuery<'_>, column: &ColumnBuffer) -> Option<String> {
    if column.count() == 0 {
        return None;
    }
    if let Some(label) = exact_label(query.query(), column) {
        return Some(label);
    }
    let index = current_index(pickers, query.stage()) % column.count();
    column.label(index).map(str::to_owned)
}

fn current_index(pickers: &Pickers, stage: ProviderPickerStage) -> usize {
    pickers
        .provider_highlight(stage)
        .map_or(0, trogonai_harness_input::Highlight::row)
}

fn team_index<A: ProviderPickerAuth>(auth: &A, slug: &str) -> Option<usize> {
    let selection = auth.loaded_team_selection()?;
    selection.teams().iter().position(|team| team.slug() == slug)
}

fn select_current_team<A: ProviderPickerAuth>(auth: &A, pickers: &mut Pickers) {
    let Some(highlight) = pickers.provider_highlight_mut(ProviderPickerStage::Team) else {
        return;
    };
    highlight.reset();
    let Some(selection) = auth.loaded_team_selection() else {
        return;
    };
    let Some(current) = selection.current_team() else {
        return;
    };
    for (index, team) in selection.teams().iter().enumerate() {
        if current != team.slug() && current != team.id() {
            continue;
        }
        highlight.select(index);
        highlight
            .scroll_to(Window::scrolled_to(0, selection.teams().len(), index, Window::DEFAULT_MAX_PICKER_ROWS).start());
        return;
    }
}

fn sync_method_selection(pickers: &mut Pickers, provider_slug: &str, method_slug: &str) {
    let Some(provider) = parse_provider_slug(provider_slug) else {
        return;
    };
    for (index, method) in provider_picker_catalog::provider_methods(provider).iter().enumerate() {
        if provider_picker_catalog::method_slug(*method) == method_slug {
            if let Some(highlight) = pickers.provider_highlight_mut(ProviderPickerStage::Method) {
                highlight.select(index);
            }
            return;
        }
    }
}

fn sync_provider_selection(pickers: &mut Pickers, slug: &str) {
    let mut slugs = [""; provider_picker_catalog::MAX_PROVIDER_OPTIONS];
    let count = provider_picker_catalog::provider_options(&mut slugs);
    for (index, candidate) in slugs[..count].iter().enumerate() {
        if *candidate != slug {
            continue;
        }
        if let Some(highlight) = pickers.provider_highlight_mut(ProviderPickerStage::Provider) {
            highlight.select(index);
            highlight.scroll_to(Window::scrolled_to(0, count, index, Window::DEFAULT_MAX_PICKER_ROWS).start());
        }
        return;
    }
}

fn open_key_stage<E: ProviderPickerEffects>(
    editor: &mut Editor,
    effects: &mut E,
    prefix: &str,
    provider_slug: &str,
    stage: ProviderPickerStage,
) -> Result<(), E::Error> {
    let method_slug = provider_picker_catalog::method_slug(Method::ApiKey);
    effects.replace_composer(editor, &format!("{prefix}{provider_slug} {method_slug} "))?;
    editor
        .pickers_mut()
        .begin_provider_picker_flow(provider_slug, method_slug, stage);
    if stage == ProviderPickerStage::ApiKey {
        effects.open_api_key_picker_inline()?;
    }
    effects.request_footer_render();
    Ok(())
}

fn commit_provider<E: ProviderPickerEffects>(
    editor: &mut Editor,
    effects: &mut E,
    provider: ProviderId,
) -> Result<(), E::Error> {
    editor.pickers_mut().clear_provider_picker_flow();
    effects.clear_composer();
    effects.apply_provider_choice(provider)?;
    effects.request_footer_render();
    Ok(())
}

fn ambient_oauth_source<A: ProviderPickerAuth>(auth: &A) -> Option<CredentialSource> {
    if !auth.available_sources().contains(CredentialSource::VercelOidcToken) {
        return None;
    }
    if auth.credential_source() == Some(CredentialSource::VercelOidcToken) {
        return None;
    }
    Some(CredentialSource::VercelOidcToken)
}

fn commit_source<E: ProviderPickerEffects, S: ProviderPickerSelection>(
    editor: &mut Editor,
    effects: &mut E,
    selection: &S,
    source: CredentialSource,
    provider: ProviderId,
) -> Result<(), E::Error> {
    editor.pickers_mut().clear_provider_picker_flow();
    effects.clear_composer();
    if effects.apply_source_choice(source)? && selection.active_provider() != provider {
        effects.apply_provider_choice(provider)?;
    }
    effects.request_footer_render();
    Ok(())
}

fn commit_team<E: ProviderPickerEffects, S: ProviderPickerSelection>(
    editor: &mut Editor,
    effects: &mut E,
    selection: &S,
    index: usize,
    provider: ProviderId,
) -> Result<(), E::Error> {
    editor.pickers_mut().clear_provider_picker_flow();
    effects.clear_composer();
    if effects.apply_team_choice(index)? && selection.active_provider() != provider {
        effects.apply_provider_choice(provider)?;
    }
    effects.request_footer_render();
    Ok(())
}

fn committed_tokens(composer: &trogonai_harness_text::Composer, query: ProviderPickerQuery<'_>) -> (String, String) {
    let after_prefix = composer.text().strip_prefix(query.prefix()).unwrap_or(composer.text());
    let tokens: Vec<&str> = after_prefix.split_whitespace().collect();
    match query.stage() {
        ProviderPickerStage::Provider => (String::new(), String::new()),
        ProviderPickerStage::Method => (tokens.first().copied().unwrap_or("").to_owned(), String::new()),
        ProviderPickerStage::Team | ProviderPickerStage::KeySource | ProviderPickerStage::ApiKey => (
            tokens.first().copied().unwrap_or("").to_owned(),
            tokens.get(1).copied().unwrap_or("").to_owned(),
        ),
    }
}

fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

#[cfg(test)]
mod tests;
