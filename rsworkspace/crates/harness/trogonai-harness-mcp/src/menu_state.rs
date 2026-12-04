//! Pure navigation state for the MCP menu.

use trogonai_harness_text::menu_query::{Field, Query};

use crate::contract::{ConfigSource, McpTransport, WorkspaceAdmission};
use crate::health::{AuthenticationState, ConnectionState, ServerSnapshot, ServerStatus};

mod constants;
pub use constants::MAX_QUERY_BYTES;
use constants::SECTIONS;

/// Which catalog the menu is browsing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Section {
    /// Configured servers.
    #[default]
    Servers,
    /// Tools on the selected server.
    Tools,
    /// Resources on the selected server.
    Resources,
    /// Prompts on the selected server.
    Prompts,
}

/// Which screen within a section is showing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Screen {
    /// The scrollable list.
    #[default]
    Browse,
    /// One server's details.
    Details,
    /// A tool, resource, or prompt preview.
    Preview,
    /// Adding a server.
    Add,
    /// Editing prompt arguments.
    Arguments,
    /// Server information.
    Info,
    /// Confirming a destructive action.
    Confirm,
}

/// Whether an asynchronous effect is still running.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    /// Nothing is in flight.
    #[default]
    Idle,
    /// Waiting on the host.
    Loading,
    /// The latest data is on screen.
    Ready,
    /// The last effect failed.
    Failed,
    /// The last effect was cancelled.
    Cancelled,
}

/// Which transport the add form is collecting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AddTransport {
    /// A local stdio command.
    #[default]
    Local,
    /// A remote HTTP endpoint.
    Http,
}

/// Something the menu can ask the host to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// Reload the current catalog.
    Refresh,
    /// Sign in to a remote server.
    Authenticate,
    /// Sign out of a remote server.
    Logout,
    /// Add a local server from the form.
    AddLocal,
    /// Add an HTTP server from the form.
    AddHttp,
    /// Remove the selected profile server.
    Remove,
    /// Trust one workspace server.
    TrustApprove,
    /// Reject one workspace server.
    TrustReject,
    /// Trust every pending workspace server.
    TrustApproveAll,
    /// Clear workspace trust decisions.
    TrustReset,
    /// Insert the open preview into the session.
    InsertPreview,
}

impl Action {
    /// Whether the question is asked on the choice's own row instead of on a
    /// screen of its own. An approval keeps its screen so it can show
    /// everything it trusts.
    #[must_use]
    pub const fn asks_in_place(self) -> bool {
        matches!(self, Self::Remove | Self::TrustReject)
    }
}

/// Which answer an in-place question has chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ConfirmationAnswer {
    /// Go ahead. A new question starts here.
    #[default]
    Yes,
    /// Back out, like Esc.
    No,
}

/// Whether `action` is offered for `server` right now.
#[must_use]
pub fn server_action_available(action: Action, server: &ServerSnapshot) -> bool {
    match action {
        Action::Authenticate => {
            server.transport == McpTransport::Http
                && server.connection != ConnectionState::Connecting
                && (server.authentication == AuthenticationState::Required
                    || (server.connection == ConnectionState::Disconnected
                        && server.authentication != AuthenticationState::Authenticated))
        }
        Action::Logout => {
            server.transport == McpTransport::Http && server.authentication == AuthenticationState::Authenticated
        }
        Action::Remove => server.source == ConfigSource::Profile,
        Action::TrustApprove => server.workspace_admission == Some(WorkspaceAdmission::Pending),
        Action::TrustReject => {
            server.source == ConfigSource::Workspace && server.workspace_admission != Some(WorkspaceAdmission::Rejected)
        }
        Action::Refresh
        | Action::AddLocal
        | Action::AddHttp
        | Action::TrustApproveAll
        | Action::TrustReset
        | Action::InsertPreview => true,
    }
}

/// What to load for one catalog section.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Request {
    /// Which generation this request belongs to.
    pub generation: u64,
    /// Which section to load.
    pub section: Section,
    /// Which server the section belongs to.
    pub server_index: usize,
    /// Which row was selected when the load started.
    pub selected_index: usize,
}

/// One action the host should run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ActionRequest {
    /// Which generation this request belongs to.
    pub generation: u64,
    /// What to run.
    pub action: Action,
    /// Which row was selected when the action started.
    pub selected_index: usize,
}

/// An asynchronous effect the menu asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Effect {
    /// Load a catalog section.
    LoadCatalog(Request),
    /// Load a preview for the selected row.
    LoadPreview(Request),
    /// Complete the current argument field.
    CompleteArgument(Request),
    /// Run one menu action.
    Action(ActionRequest),
    /// Cancel one generation.
    Cancel(u64),
}

/// How far to move the selection or scroll window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Move {
    /// Positive moves down, negative moves up.
    pub delta: i8,
    /// How many rows exist.
    pub item_count: usize,
    /// How many rows fit on screen.
    pub visible_count: usize,
}

/// Something that happened in the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Event {
    /// Open the menu with this many servers.
    Open(usize),
    /// Close the menu.
    Close,
    /// Go back one screen.
    Back,
    /// Move the selection.
    Move(Move),
    /// Scroll the preview window.
    ScrollPreview {
        /// Positive scrolls down.
        delta: i8,
        /// How many preview rows exist.
        row_count: usize,
    },
    /// Move to the next or previous section.
    CycleSection(i8),
    /// Switch the add form between local and HTTP.
    CycleAddTransport,
    /// Move between add-form fields.
    MoveAddField {
        /// Positive moves down.
        delta: i8,
        /// How many fields exist.
        field_count: usize,
    },
    /// Move between argument fields.
    MoveArgument {
        /// Positive moves down.
        delta: i8,
        /// How many fields exist.
        field_count: usize,
    },
    /// Start editing the filter query.
    BeginFilter,
    /// Append one printable byte to the filter.
    AppendFilterByte(u8),
    /// Delete the last filter byte.
    DeleteFilterByte,
    /// Clear the filter text but keep filtering active.
    ClearFilterText,
    /// Turn filtering off.
    ClearFilter,
    /// Show server details.
    ShowDetails,
    /// Show the add-server form.
    ShowAdd,
    /// Show prompt arguments.
    ShowArguments(usize),
    /// Show server information.
    ShowInfo,
    /// Ask to confirm an action.
    ShowConfirmation(Action),
    /// Choose an answer to a question asked on the choice's own row.
    AnswerConfirmation(ConfirmationAnswer),
    /// Act on the answer the open confirmation has chosen.
    AcceptConfirmation,
    /// Start loading a preview.
    BeginPreview,
    /// Ask for argument completion.
    RequestCompletion,
    /// Run one action.
    RequestAction(Action),
    /// A catalog load finished.
    CatalogLoaded {
        /// Which generation finished.
        generation: u64,
        /// How many rows came back.
        item_count: usize,
    },
    /// A preview load finished.
    PreviewLoaded(u64),
    /// An argument completion finished.
    CompletionLoaded(u64),
    /// An action finished successfully.
    ActionSucceeded(u64),
    /// An effect failed.
    EffectFailed(u64),
    /// An effect was cancelled.
    EffectCancelled(u64),
}

/// Everything the menu remembers between events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    /// Whether the menu is open.
    pub active: bool,
    /// Which catalog section is showing.
    pub section: Section,
    /// Which screen is showing.
    pub screen: Screen,
    /// Which row is selected in the current list.
    pub selected_index: usize,
    /// Which server row was last selected on the servers section.
    pub selected_server_index: usize,
    /// Where the visible window starts in a long list or preview.
    pub window_start: usize,
    /// Whether an effect is in flight.
    pub load_state: LoadState,
    /// The next generation number to hand out.
    pub next_generation: u64,
    /// Which generation is currently in flight, if any.
    pub pending_generation: Option<u64>,
    /// Which action is waiting for confirmation.
    pub confirmation_action: Option<Action>,
    /// Which answer an in-place question has chosen.
    pub confirmation_answer: ConfirmationAnswer,
    /// Which transport the add form is collecting.
    pub add_transport: AddTransport,
    /// Which add-form field is focused.
    pub add_field_index: usize,
    /// Which argument field is focused.
    pub argument_index: usize,
    /// Whether the filter editor is active.
    pub filter_active: bool,
    /// How many bytes of [`Self::query`] are in use.
    pub query_len: usize,
    /// The in-progress filter query.
    pub query: [u8; MAX_QUERY_BYTES],
}

impl Default for State {
    fn default() -> Self {
        Self {
            active: false,
            section: Section::Servers,
            screen: Screen::Browse,
            selected_index: 0,
            selected_server_index: 0,
            window_start: 0,
            load_state: LoadState::Idle,
            next_generation: 1,
            pending_generation: None,
            confirmation_action: None,
            confirmation_answer: ConfirmationAnswer::Yes,
            add_transport: AddTransport::Local,
            add_field_index: 0,
            argument_index: 0,
            filter_active: false,
            query_len: 0,
            query: [0; MAX_QUERY_BYTES],
        }
    }
}

impl State {
    /// The current filter query as UTF-8 when every byte is ASCII.
    #[must_use]
    pub fn query_text(&self) -> &str {
        std::str::from_utf8(&self.query[..self.query_len]).unwrap_or("")
    }
}

/// Applies one event and returns any effect it described.
#[must_use]
pub fn apply(state: &mut State, event: Event) -> Option<Effect> {
    match event {
        Event::Open(server_count) => {
            *state = State::default();
            state.active = true;
            state.load_state = LoadState::Ready;
            clamp_selection(state, server_count, server_count);
            None
        }
        Event::Close => {
            let pending = state.pending_generation;
            *state = State::default();
            pending.map(Effect::Cancel)
        }
        Event::Back => {
            if !state.active {
                return None;
            }
            if state.screen == Screen::Browse {
                return apply(state, Event::Close);
            }
            state.screen = if asks_in_place(state) || state.confirmation_action == Some(Action::Authenticate) {
                Screen::Details
            } else {
                Screen::Browse
            };
            state.confirmation_action = None;
            state.confirmation_answer = ConfirmationAnswer::Yes;
            state.argument_index = 0;
            let pending = state.pending_generation.take();
            if pending.is_some() {
                state.load_state = LoadState::Cancelled;
            }
            pending.map(Effect::Cancel)
        }
        Event::Move(movement) => {
            if !state.active || movement.item_count == 0 || movement.delta == 0 {
                return None;
            }
            state.selected_index = if movement.delta > 0 {
                (state.selected_index + 1) % movement.item_count
            } else if state.selected_index == 0 {
                movement.item_count - 1
            } else {
                state.selected_index - 1
            };
            clamp_selection(state, movement.item_count, movement.visible_count);
            if state.section == Section::Servers {
                state.selected_server_index = state.selected_index;
            }
            None
        }
        Event::ScrollPreview { delta, row_count } => {
            if !state.active
                || !matches!(state.screen, Screen::Preview | Screen::Details)
                || row_count == 0
                || delta == 0
            {
                return None;
            }
            if delta > 0 {
                state.window_start = (state.window_start + 1).min(row_count - 1);
            } else {
                state.window_start = state.window_start.saturating_sub(1);
            }
            None
        }
        Event::CycleSection(delta) => {
            if !state.active || delta == 0 {
                return None;
            }
            let current_index = SECTIONS
                .iter()
                .position(|section| *section == state.section)
                .expect("section is always one of SECTIONS");
            let section_index = if delta > 0 {
                (current_index + 1) % SECTIONS.len()
            } else if current_index == 0 {
                SECTIONS.len() - 1
            } else {
                current_index - 1
            };
            state.section = SECTIONS[section_index];
            state.screen = Screen::Browse;
            state.selected_index = 0;
            state.window_start = 0;
            state.filter_active = false;
            state.query_len = 0;
            if state.section == Section::Servers {
                state.selected_index = state.selected_server_index;
                state.load_state = LoadState::Ready;
                return None;
            }
            Some(begin_effect(state, BeginEffect::LoadCatalog))
        }
        Event::CycleAddTransport => {
            if state.active && state.screen == Screen::Add {
                state.add_transport = if state.add_transport == AddTransport::Local {
                    AddTransport::Http
                } else {
                    AddTransport::Local
                };
                state.add_field_index = 0;
            }
            None
        }
        Event::BeginFilter => {
            if state.active && state.screen == Screen::Browse && state.section != Section::Servers {
                state.filter_active = true;
                state.selected_index = 0;
                state.window_start = 0;
            }
            None
        }
        Event::AppendFilterByte(byte) => {
            if state.filter_active && state.query_len < MAX_QUERY_BYTES && (0x20..0x7f).contains(&byte) {
                state.query[state.query_len] = byte;
                state.query_len += 1;
                state.selected_index = 0;
                state.window_start = 0;
            }
            None
        }
        Event::DeleteFilterByte => {
            if state.filter_active && state.query_len > 0 {
                state.query_len -= 1;
                state.selected_index = 0;
                state.window_start = 0;
            }
            None
        }
        Event::ClearFilterText => {
            if state.filter_active {
                state.query_len = 0;
                state.selected_index = 0;
                state.window_start = 0;
            }
            None
        }
        Event::ClearFilter => {
            state.filter_active = false;
            state.query_len = 0;
            state.selected_index = 0;
            state.window_start = 0;
            None
        }
        Event::MoveAddField { delta, field_count } => {
            if !state.active || state.screen != Screen::Add || field_count == 0 || delta == 0 {
                return None;
            }
            state.add_field_index = if delta > 0 {
                (state.add_field_index + 1) % field_count
            } else if state.add_field_index == 0 {
                field_count - 1
            } else {
                state.add_field_index - 1
            };
            None
        }
        Event::MoveArgument { delta, field_count } => {
            if !state.active || state.screen != Screen::Arguments || field_count == 0 || delta == 0 {
                return None;
            }
            state.argument_index = if delta > 0 {
                (state.argument_index + 1) % field_count
            } else if state.argument_index == 0 {
                field_count - 1
            } else {
                state.argument_index - 1
            };
            None
        }
        Event::ShowDetails => {
            if state.active && state.section == Section::Servers {
                state.screen = Screen::Details;
                state.window_start = 0;
            }
            None
        }
        Event::ShowAdd => {
            if state.active {
                state.screen = Screen::Add;
                state.add_field_index = 0;
            }
            None
        }
        Event::ShowArguments(field_count) => {
            if state.active && state.section != Section::Servers && field_count > 0 {
                state.screen = Screen::Arguments;
                state.filter_active = false;
                state.argument_index = 0;
            }
            None
        }
        Event::ShowInfo => {
            if state.active && state.section == Section::Servers {
                state.screen = Screen::Info;
            }
            None
        }
        Event::ShowConfirmation(action) => {
            if state.active {
                state.screen = Screen::Confirm;
                state.confirmation_action = Some(action);
                state.confirmation_answer = ConfirmationAnswer::Yes;
            }
            None
        }
        Event::AnswerConfirmation(answer) => {
            if state.active && asks_in_place(state) {
                state.confirmation_answer = answer;
            }
            None
        }
        Event::AcceptConfirmation => {
            if !state.active || state.screen != Screen::Confirm {
                return None;
            }
            let action = state.confirmation_action?;
            if asks_in_place(state) && state.confirmation_answer == ConfirmationAnswer::No {
                return apply(state, Event::Back);
            }
            apply(state, Event::RequestAction(action))
        }
        Event::BeginPreview => {
            if !state.active || state.section == Section::Servers {
                return None;
            }
            state.filter_active = false;
            Some(begin_effect(state, BeginEffect::LoadPreview))
        }
        Event::RequestCompletion => {
            if !state.active || state.screen != Screen::Arguments {
                return None;
            }
            Some(begin_effect(state, BeginEffect::CompleteArgument))
        }
        Event::RequestAction(action) => {
            if !state.active || (action == Action::InsertPreview && state.screen != Screen::Preview) {
                return None;
            }
            if requires_confirmation(action)
                && (state.screen != Screen::Confirm || state.confirmation_action != Some(action))
            {
                return None;
            }
            Some(begin_effect(state, BeginEffect::Action(action)))
        }
        Event::CatalogLoaded { generation, item_count } => {
            if state.pending_generation != Some(generation) {
                return None;
            }
            state.pending_generation = None;
            state.load_state = LoadState::Ready;
            state.confirmation_action = None;
            clamp_selection(state, item_count, item_count);
            state.screen = Screen::Browse;
            None
        }
        Event::PreviewLoaded(generation) => {
            if state.pending_generation != Some(generation) {
                return None;
            }
            state.pending_generation = None;
            state.load_state = LoadState::Ready;
            state.screen = Screen::Preview;
            state.window_start = 0;
            None
        }
        Event::CompletionLoaded(generation) => {
            if state.pending_generation != Some(generation) {
                return None;
            }
            state.pending_generation = None;
            state.load_state = LoadState::Ready;
            None
        }
        Event::ActionSucceeded(generation) => {
            if state.pending_generation != Some(generation) {
                return None;
            }
            state.pending_generation = None;
            state.load_state = LoadState::Ready;
            state.confirmation_action = None;
            state.confirmation_answer = ConfirmationAnswer::Yes;
            None
        }
        Event::EffectFailed(generation) => {
            if state.pending_generation != Some(generation) {
                return None;
            }
            state.pending_generation = None;
            state.load_state = LoadState::Failed;
            None
        }
        Event::EffectCancelled(generation) => {
            if state.pending_generation != Some(generation) {
                return None;
            }
            state.pending_generation = None;
            state.load_state = LoadState::Cancelled;
            None
        }
    }
}

/// Whether `text` matches `query` under the menu's filter rules.
#[must_use]
pub fn text_matches_query(text: &str, query: &str) -> bool {
    Query::new(query).rank(&[Field::name(text)]).is_some()
}

/// Whether a server is waiting on the user: the servers the list puts under
/// its "Needs attention" heading. A server the user switched off or rejected
/// made that choice, so it does not wait.
#[must_use]
pub fn server_needs_attention(server: &ServerSnapshot) -> bool {
    match server.workspace_admission {
        Some(WorkspaceAdmission::Rejected) => false,
        Some(WorkspaceAdmission::Pending) => true,
        _ => matches!(
            ServerStatus::classify(server.connection, server.authentication, false),
            ServerStatus::NeedsAuth | ServerStatus::Failed
        ),
    }
}

/// The order the server list shows: the servers that work, then the ones that
/// need attention, each group by name.
///
/// The menu's selection is a position in this order. [`Self::snapshot_index`]
/// turns a position back into the index of the server in the list it was built
/// from, which is what anything acting on the selected server must use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerOrder {
    snapshot_indices: Vec<usize>,
    attention_start: Option<usize>,
}

impl ServerOrder {
    /// Orders `servers` for display.
    #[must_use]
    pub fn of(servers: &[ServerSnapshot]) -> Self {
        let mut working = Vec::new();
        let mut attention = Vec::new();
        for (index, server) in servers.iter().enumerate() {
            if server_needs_attention(server) {
                attention.push(index);
            } else {
                working.push(index);
            }
        }
        let by_name = |left: &usize, right: &usize| {
            let name = |index: &usize| {
                servers[*index]
                    .configured_name
                    .bytes()
                    .map(|byte| byte.to_ascii_lowercase())
            };
            name(left).cmp(name(right))
        };
        working.sort_by(by_name);
        attention.sort_by(by_name);
        let attention_start = (!attention.is_empty()).then_some(working.len());
        working.extend(attention);
        Self {
            snapshot_indices: working,
            attention_start,
        }
    }

    /// How many servers the list shows.
    #[must_use]
    pub fn len(&self) -> usize {
        self.snapshot_indices.len()
    }

    /// Whether the list shows no server.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.snapshot_indices.is_empty()
    }

    /// The position where the servers that need attention start, when the list
    /// has any.
    #[must_use]
    pub fn attention_start(&self) -> Option<usize> {
        self.attention_start
    }

    /// The index in the original list of the server shown at `position`.
    #[must_use]
    pub fn snapshot_index(&self, position: usize) -> Option<usize> {
        self.snapshot_indices.get(position).copied()
    }

    /// The original-list indices in display order.
    #[must_use]
    pub fn snapshot_indices(&self) -> &[usize] {
        &self.snapshot_indices
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum BeginEffect {
    LoadCatalog,
    LoadPreview,
    CompleteArgument,
    Action(Action),
}

fn asks_in_place(state: &State) -> bool {
    state.screen == Screen::Confirm && state.confirmation_action.is_some_and(Action::asks_in_place)
}

fn requires_confirmation(action: Action) -> bool {
    matches!(
        action,
        Action::Authenticate
            | Action::Logout
            | Action::Remove
            | Action::TrustReject
            | Action::TrustApproveAll
            | Action::TrustReset
    )
}

fn begin_effect(state: &mut State, effect: BeginEffect) -> Effect {
    let generation = state.next_generation;
    state.next_generation = state.next_generation.wrapping_add(1);
    if state.next_generation == 0 {
        state.next_generation = 1;
    }
    state.pending_generation = Some(generation);
    state.load_state = LoadState::Loading;
    match effect {
        BeginEffect::LoadCatalog => Effect::LoadCatalog(Request {
            generation,
            section: state.section,
            server_index: state.selected_server_index,
            selected_index: state.selected_index,
        }),
        BeginEffect::LoadPreview => Effect::LoadPreview(Request {
            generation,
            section: state.section,
            server_index: state.selected_server_index,
            selected_index: state.selected_index,
        }),
        BeginEffect::CompleteArgument => Effect::CompleteArgument(Request {
            generation,
            section: state.section,
            server_index: state.selected_server_index,
            selected_index: state.selected_index,
        }),
        BeginEffect::Action(action) => Effect::Action(ActionRequest {
            generation,
            action,
            selected_index: state.selected_index,
        }),
    }
}

fn clamp_selection(state: &mut State, item_count: usize, visible_count: usize) {
    if item_count == 0 {
        state.selected_index = 0;
        state.window_start = 0;
        return;
    }
    state.selected_index = state.selected_index.min(item_count - 1);
    let visible = visible_count.min(item_count).max(1);
    if state.selected_index < state.window_start {
        state.window_start = state.selected_index;
    }
    if state.selected_index >= state.window_start + visible {
        state.window_start = state.selected_index - visible + 1;
    }
    state.window_start = state.window_start.min(item_count - visible);
}

#[cfg(test)]
mod tests;
