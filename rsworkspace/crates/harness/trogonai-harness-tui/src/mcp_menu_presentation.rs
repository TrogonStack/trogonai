//! MCP footer-menu row layout and rendering.

pub use crate::constants::MAX_INLINE_ROWS;
use crate::constants::{ANSWERS_WIDTH, ROOMY_HEADER_ROWS, SERVER_CHOICES, SIGN_IN_LABEL};
use trogonai_harness_mcp::contract::{ConfigSource, McpTransport, WorkspaceAdmission};
use trogonai_harness_mcp::health::{
    AuthenticationState, CapabilityCounts, ConfigurationIssue, ConnectionState, ServerSnapshot, ServerStatus,
};
use trogonai_harness_mcp::menu_state::{Action, AddTransport, ConfirmationAnswer, LoadState, Screen, Section};
use trogonai_harness_mcp::server_runtime::catalog::{PromptSummary, ResourceSummary};
use trogonai_harness_render::facade::{RESET_STYLE, RenderTheme};
use trogonai_harness_render::row_text::{append_clipped, append_single_line_ellipsized, append_spaces_to_column};
use trogonai_harness_text::menu_query::{Field, Query, Tier, filter_floor};
use trogonai_harness_text::terminal::ProseDisplay;
use trogonai_harness_text::utf8_sequence_len;
use trogonai_harness_text::width::{
    display_unit_at, prefix_by_width, trim_break_whitespace, visible_width_ignoring_ansi,
};

/// Which MCP catalog section the menu is browsing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum McpMenuSection {
    /// Configured MCP servers.
    #[default]
    Servers,
    /// Tools exposed by connected servers.
    Tools,
    /// Resources and resource templates exposed by connected servers.
    Resources,
    /// Prompts exposed by connected servers.
    Prompts,
}

/// Which MCP menu screen is active.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum McpMenuScreen {
    /// Browse the selected catalog section.
    #[default]
    Browse,
    /// Inspect one selected item.
    Details,
    /// Preview an item before inserting it.
    Preview,
    /// Configure a new server.
    Add,
    /// Edit tool or prompt arguments.
    Arguments,
    /// Show explanatory information.
    Info,
    /// Confirm a gated action.
    Confirm,
}

/// Whether an MCP menu load is in flight.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum McpMenuLoadState {
    /// No load has started.
    #[default]
    Idle,
    /// A load is in progress.
    Loading,
    /// The latest load completed.
    Ready,
    /// The latest load failed.
    Failed,
    /// The latest load was cancelled.
    Cancelled,
}

/// Transport choice while adding an MCP server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum McpAddTransport {
    /// Launch a local child process.
    #[default]
    Local,
    /// Connect over streamable HTTP.
    Http,
}

/// Confirmation-gated MCP menu action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpMenuAction {
    /// Refresh server state and catalogs.
    Refresh,
    /// Authenticate with the selected server.
    Authenticate,
    /// End the selected server's authenticated session.
    Logout,
    /// Add a local-process server.
    AddLocal,
    /// Add an HTTP server.
    AddHttp,
    /// Remove the selected server.
    Remove,
    /// Approve the selected workspace trust request.
    TrustApprove,
    /// Reject the selected workspace trust request.
    TrustReject,
    /// Approve all workspace trust requests.
    TrustApproveAll,
    /// Reset workspace trust decisions.
    TrustReset,
    /// Insert the current preview.
    InsertPreview,
}

/// Which answer an in-place MCP question has chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum McpMenuAnswer {
    /// Go ahead.
    #[default]
    Yes,
    /// Back out.
    No,
}

impl From<trogonai_harness_mcp::menu_state::Action> for McpMenuAction {
    fn from(action: trogonai_harness_mcp::menu_state::Action) -> Self {
        match action {
            Action::Refresh => Self::Refresh,
            Action::Authenticate => Self::Authenticate,
            Action::Logout => Self::Logout,
            Action::AddLocal => Self::AddLocal,
            Action::AddHttp => Self::AddHttp,
            Action::Remove => Self::Remove,
            Action::TrustApprove => Self::TrustApprove,
            Action::TrustReject => Self::TrustReject,
            Action::TrustApproveAll => Self::TrustApproveAll,
            Action::TrustReset => Self::TrustReset,
            Action::InsertPreview => Self::InsertPreview,
        }
    }
}

impl McpMenuAction {
    /// Whether the question is asked on the choice's own row.
    #[must_use]
    pub const fn asks_in_place(self) -> bool {
        matches!(self, Self::Remove | Self::TrustReject)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Authenticate => "Log in",
            Self::Logout => "Log out",
            Self::Remove => "Remove",
            Self::TrustApprove => "Approve",
            Self::TrustReject => "Reject",
            Self::Refresh => "Reload",
            Self::AddLocal | Self::AddHttp => "Add",
            Self::TrustApproveAll => "Approve all",
            Self::TrustReset => "Reset",
            Self::InsertPreview => "Insert",
        }
    }
}

/// MCP menu navigation and filter state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpMenuState {
    /// Whether the menu is open.
    pub active: bool,
    /// Catalog section currently shown.
    pub section: McpMenuSection,
    /// Screen currently shown.
    pub screen: McpMenuScreen,
    /// Selected row in the active section.
    pub selected_index: usize,
    /// Selected server row.
    pub selected_server_index: usize,
    /// First visible row in the browsing window.
    pub window_start: usize,
    /// Current asynchronous load state.
    pub load_state: McpMenuLoadState,
    /// Action awaiting confirmation.
    pub confirmation_action: Option<McpMenuAction>,
    /// Answer chosen on an in-place question.
    pub confirmation_answer: McpMenuAnswer,
    /// Transport selected on the add screen.
    pub add_transport: McpAddTransport,
    /// Selected field on the add screen.
    pub add_field_index: usize,
    /// Selected argument field.
    pub argument_index: usize,
    /// Active catalog filter.
    pub query: String,
}

impl McpMenuState {
    /// Returns the active catalog filter.
    #[must_use]
    pub fn query_text(&self) -> &str {
        &self.query
    }
}

impl From<&trogonai_harness_mcp::menu_state::State> for McpMenuState {
    fn from(state: &trogonai_harness_mcp::menu_state::State) -> Self {
        Self {
            active: state.active,
            section: match state.section {
                Section::Servers => McpMenuSection::Servers,
                Section::Tools => McpMenuSection::Tools,
                Section::Resources => McpMenuSection::Resources,
                Section::Prompts => McpMenuSection::Prompts,
            },
            screen: match state.screen {
                Screen::Browse => McpMenuScreen::Browse,
                Screen::Details => McpMenuScreen::Details,
                Screen::Preview => McpMenuScreen::Preview,
                Screen::Add => McpMenuScreen::Add,
                Screen::Arguments => McpMenuScreen::Arguments,
                Screen::Info => McpMenuScreen::Info,
                Screen::Confirm => McpMenuScreen::Confirm,
            },
            selected_index: state.selected_index,
            selected_server_index: state.selected_server_index,
            window_start: state.window_start,
            load_state: match state.load_state {
                LoadState::Idle => McpMenuLoadState::Idle,
                LoadState::Loading => McpMenuLoadState::Loading,
                LoadState::Ready => McpMenuLoadState::Ready,
                LoadState::Failed => McpMenuLoadState::Failed,
                LoadState::Cancelled => McpMenuLoadState::Cancelled,
            },
            confirmation_action: state.confirmation_action.map(McpMenuAction::from),
            confirmation_answer: match state.confirmation_answer {
                ConfirmationAnswer::Yes => McpMenuAnswer::Yes,
                ConfirmationAnswer::No => McpMenuAnswer::No,
            },
            add_transport: match state.add_transport {
                AddTransport::Local => McpAddTransport::Local,
                AddTransport::Http => McpAddTransport::Http,
            },
            add_field_index: state.add_field_index,
            argument_index: state.argument_index,
            query: state.query_text().to_owned(),
        }
    }
}

/// One argument field shown on the MCP arguments screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpMenuArgumentField<'a> {
    /// Argument name.
    pub name: &'a str,
    /// Whether the argument must be supplied.
    pub required: bool,
    /// Current argument value.
    pub value: &'a str,
}

/// One server row as the MCP menu needs to paint it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpMenuServerRow {
    /// Configured server name.
    pub configured_name: String,
    /// Configuration layer that declared the server.
    pub source: ConfigSource,
    /// Whether startup requires this server.
    pub required: bool,
    /// Configured transport.
    pub transport: McpTransport,
    /// Negotiated MCP protocol version.
    pub protocol_version: Option<String>,
    /// Current connection state.
    pub connection: ConnectionState,
    /// Whether the server is reloading.
    pub reloading: bool,
    /// Workspace admission state, when applicable.
    pub workspace_admission: Option<WorkspaceAdmission>,
    /// Current authentication state.
    pub authentication: AuthenticationState,
    /// Counts of advertised capabilities.
    pub counts: CapabilityCounts,
    /// Most recent failure message.
    pub failure: Option<String>,
    /// Choices the server's screen offers right now.
    pub choices: Vec<McpMenuAction>,
}

impl McpMenuServerRow {
    /// Builds a presentation row from a runtime server snapshot.
    #[must_use]
    pub fn from_snapshot(snapshot: &ServerSnapshot) -> Self {
        Self {
            configured_name: snapshot.configured_name.clone(),
            source: snapshot.source,
            required: snapshot.required,
            transport: snapshot.transport,
            protocol_version: snapshot.protocol_version.clone(),
            connection: snapshot.connection,
            reloading: false,
            workspace_admission: snapshot.workspace_admission,
            authentication: snapshot.authentication,
            counts: snapshot.counts,
            failure: snapshot.failure.clone(),
            choices: SERVER_CHOICES
                .into_iter()
                .filter(|action| trogonai_harness_mcp::menu_state::server_action_available(*action, snapshot))
                .map(McpMenuAction::from)
                .collect(),
        }
    }
}

/// One current authentication attempt supplied by the native owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct McpMenuSignIn<'a> {
    /// The configured identity owning this attempt.
    pub server_name: &'a str,
    /// The configuration authority owning this attempt.
    pub source: ConfigSource,
    /// The authorized destination, once discovery has announced it.
    pub url: Option<&'a str>,
}

/// Inputs needed to paint the MCP footer menu.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpMenuProjection<'a> {
    /// Menu navigation and filter state.
    pub state: McpMenuState,
    /// Server rows in the order the list shows them.
    pub servers: &'a [McpMenuServerRow],
    /// Where the servers that need attention start in `servers`.
    pub attention_start: Option<usize>,
    /// Tool names.
    pub tools: &'a [&'a str],
    /// Resource summaries.
    pub resources: &'a [ResourceSummary],
    /// Resource-template summaries.
    pub resource_templates: &'a [ResourceSummary],
    /// Prompt summaries.
    pub prompts: &'a [PromptSummary],
    /// Problems found while reading project configuration.
    pub configuration_issues: &'a [ConfigurationIssue],
    /// Current item preview.
    pub preview: Option<&'a str>,
    /// Current user-facing feedback.
    pub feedback: Option<&'a str>,
    /// The authority-validated current sign-in attempt.
    pub sign_in: Option<McpMenuSignIn<'a>>,
    /// Draft server name.
    pub add_name: &'a str,
    /// Draft server target.
    pub add_target: &'a str,
    /// Draft local-server arguments.
    pub add_arguments: &'a str,
    /// Combined add-screen draft.
    pub add_draft: &'a str,
    /// Argument fields for the selected item.
    pub arguments: &'a [McpMenuArgumentField<'a>],
    /// Draft value for the selected argument.
    pub argument_draft: &'a str,
}

enum ServerListLine {
    Server(usize),
    Blank,
    Heading,
}

impl<'a> McpMenuProjection<'a> {
    fn selected_sign_in(&self) -> Option<McpMenuSignIn<'a>> {
        self.sign_in.filter(|waiting| {
            self.selected_server()
                .is_some_and(|server| server.configured_name == waiting.server_name && server.source == waiting.source)
        })
    }

    /// Returns the number of rows matching the current section and filter.
    #[must_use]
    pub fn item_count(&self) -> usize {
        match self.state.section {
            McpMenuSection::Servers => self.servers.len(),
            McpMenuSection::Tools => count_matching_tools(self.tools, self.state.query_text()),
            McpMenuSection::Resources => {
                count_matching_resources(self.resources, self.resource_templates, self.state.query_text())
            }
            McpMenuSection::Prompts => count_matching_prompts(self.prompts, self.state.query_text()),
        }
    }

    fn attention_heading_lines(&self) -> usize {
        if self.state.section != McpMenuSection::Servers {
            return 0;
        }
        match self.attention_start {
            Some(0) => 1,
            Some(start) if start < self.servers.len() => 2,
            _ => 0,
        }
    }

    fn server_list_line_count(&self) -> usize {
        self.servers.len() + self.attention_heading_lines()
    }

    fn server_list_line_of(&self, position: usize) -> usize {
        match self.attention_start {
            Some(start) if position >= start => position + self.attention_heading_lines(),
            _ => position,
        }
    }

    fn server_list_line(&self, line: usize) -> Option<ServerListLine> {
        let heading = self.attention_heading_lines();
        let start = self.attention_start.filter(|_| heading > 0);
        match start {
            Some(start) if line + 1 == start + heading => Some(ServerListLine::Heading),
            Some(start) if line >= start && line < start + heading => Some(ServerListLine::Blank),
            Some(start) if line > start => Some(ServerListLine::Server(line - heading)),
            _ => (line < self.servers.len()).then_some(ServerListLine::Server(line)),
        }
    }

    /// Returns the selected server row.
    #[must_use]
    pub fn selected_server(&self) -> Option<&McpMenuServerRow> {
        self.servers.get(self.state.selected_server_index)
    }

    /// Returns the matching resource at `index`.
    #[must_use]
    pub fn resource_at(&self, index: usize) -> Option<&ResourceSummary> {
        matching_resources(self.resources, self.resource_templates, self.state.query_text()).nth(index)
    }

    /// Returns the matching tool name at `index`.
    #[must_use]
    pub fn tool_at(&self, index: usize) -> Option<&'a str> {
        matching_tools(self.tools, self.state.query_text()).nth(index).copied()
    }

    /// Returns the matching prompt at `index`.
    #[must_use]
    pub fn prompt_at(&self, index: usize) -> Option<&PromptSummary> {
        matching_prompts(self.prompts, self.state.query_text()).nth(index)
    }
}

fn matching_tools<'a>(items: &'a [&str], query: &str) -> impl Iterator<Item = &'a &'a str> {
    let query = Query::new(query);
    let floor = filter_floor(items.iter().map(|name| query.rank(&[Field::name(name)])));
    items
        .iter()
        .filter(move |name| query.rank(&[Field::name(name)]).is_some_and(|(tier, _)| tier >= floor))
}

fn count_matching_tools(items: &[&str], query: &str) -> usize {
    matching_tools(items, query).count()
}

fn resource_match(item: &ResourceSummary, query: &Query<'_>) -> Option<(Tier, usize)> {
    query.rank(&[
        Field::name(&item.name),
        Field::text(&item.uri),
        Field::name(item.title.as_deref().unwrap_or("")),
        Field::text(item.description.as_deref().unwrap_or("")),
    ])
}

fn matching_resources<'a>(
    resources: &'a [ResourceSummary],
    templates: &'a [ResourceSummary],
    query: &str,
) -> impl Iterator<Item = &'a ResourceSummary> {
    let query = Query::new(query);
    let floor = filter_floor(
        resources
            .iter()
            .chain(templates)
            .map(|item| resource_match(item, &query)),
    );
    resources
        .iter()
        .chain(templates)
        .filter(move |item| resource_match(item, &query).is_some_and(|(tier, _)| tier >= floor))
}

fn count_matching_resources(resources: &[ResourceSummary], templates: &[ResourceSummary], query: &str) -> usize {
    matching_resources(resources, templates, query).count()
}

fn prompt_match(item: &PromptSummary, query: &Query<'_>) -> Option<(Tier, usize)> {
    query.rank(&[
        Field::name(&item.name),
        Field::name(item.title.as_deref().unwrap_or("")),
        Field::text(item.description.as_deref().unwrap_or("")),
    ])
}

fn matching_prompts<'a>(items: &'a [PromptSummary], query: &str) -> impl Iterator<Item = &'a PromptSummary> {
    let query = Query::new(query);
    let floor = filter_floor(items.iter().map(|item| prompt_match(item, &query)));
    items
        .iter()
        .filter(move |item| prompt_match(item, &query).is_some_and(|(tier, _)| tier >= floor))
}

fn count_matching_prompts(items: &[PromptSummary], query: &str) -> usize {
    matching_prompts(items, query).count()
}

/// Total rows occupied by the MCP menu at one terminal width.
#[must_use]
pub fn menu_row_count(projection: &McpMenuProjection<'_>, width: u16, max_rows: u16) -> u16 {
    if !projection.state.active || max_rows == 0 {
        return 0;
    }
    let header_rows = if max_rows > 2 { ROOMY_HEADER_ROWS } else { 0 };
    let body_budget = max_rows - header_rows;
    if body_budget == 0 {
        return header_rows;
    }
    let body_rows = match projection.state.screen {
        McpMenuScreen::Browse => {
            let lines = if projection.state.section == McpMenuSection::Servers {
                projection.server_list_line_count()
            } else {
                projection.item_count()
            };
            lines.max(1).min(body_budget as usize) as u16
        }
        McpMenuScreen::Details => server_screen_row_count(projection, width),
        McpMenuScreen::Preview => preview_visual_row_count(projection.preview, width).min(body_budget),
        McpMenuScreen::Add => (if projection.state.add_transport == McpAddTransport::Local {
            5
        } else {
            4
        })
        .min(body_budget),
        McpMenuScreen::Arguments => (projection.arguments.len().max(1).min(body_budget as usize)) as u16,
        McpMenuScreen::Info => 7.min(body_budget),
        McpMenuScreen::Confirm if asks_in_place(projection) => server_screen_row_count(projection, width),
        McpMenuScreen::Confirm => 1,
    };
    header_rows + body_rows.min(body_budget)
}

fn asks_in_place(projection: &McpMenuProjection<'_>) -> bool {
    projection.state.screen == McpMenuScreen::Confirm
        && projection
            .state
            .confirmation_action
            .is_some_and(McpMenuAction::asks_in_place)
}

/// Logical server rows, including a wrapped waiting address.
#[must_use]
pub fn server_screen_visual_row_count(projection: &McpMenuProjection<'_>, width: u16) -> u16 {
    server_screen_row_count(projection, width)
}

fn server_screen_row_count(projection: &McpMenuProjection<'_>, width: u16) -> u16 {
    let facts = projection
        .selected_server()
        .map_or(1, |server| server_screen_rows(server).len().max(1) as u16);
    facts.saturating_add(
        projection
            .selected_sign_in()
            .map_or(0, |waiting| sign_in_row_count(waiting, width)),
    )
}

/// Selectable body rows visible within one row budget.
#[must_use]
pub fn visible_items_for_budget(row_budget: u16) -> u16 {
    let header_rows = if row_budget > 2 { ROOMY_HEADER_ROWS } else { 0 };
    row_budget.saturating_sub(header_rows).max(1)
}

/// Inline row budget the MCP menu may claim in a terminal of `terminal_rows`.
#[must_use]
pub fn inline_row_budget(terminal_rows: u16) -> u16 {
    MAX_INLINE_ROWS.min(terminal_rows.saturating_sub(3))
}

/// Renders every MCP menu row that fits within `max_rows`.
#[must_use]
pub fn compose_mcp_menu_rows(
    theme: &RenderTheme,
    projection: &McpMenuProjection<'_>,
    width: u16,
    max_rows: u16,
) -> Vec<String> {
    let row_count = menu_row_count(projection, width, max_rows);
    (0..row_count)
        .map(|row_index| compose_mcp_menu_row(theme, projection, row_index, width, row_count))
        .collect()
}

/// Renders one MCP menu row.
#[must_use]
pub fn compose_mcp_menu_row(
    theme: &RenderTheme,
    projection: &McpMenuProjection<'_>,
    row_index: u16,
    width: u16,
    row_count: u16,
) -> String {
    if width == 0 || row_index >= row_count || !projection.state.active {
        return String::new();
    }
    let show_header = row_count > 2;
    let body_start = if show_header { ROOMY_HEADER_ROWS } else { 0 };
    if show_header && row_index == 0 {
        return compose_header(theme, projection, width);
    }
    if show_header
        && row_index == 1
        && projection.feedback.is_none()
        && projection.state.screen == McpMenuScreen::Browse
        && projection.state.section == McpMenuSection::Servers
        && !projection.configuration_issues.is_empty()
    {
        return compose_configuration_issue_row(theme, projection.configuration_issues, width);
    }
    if show_header && row_index == 1 {
        if let Some(feedback) = projection.feedback {
            let style: &str = if projection.state.load_state == McpMenuLoadState::Failed {
                &theme.warning_style
            } else {
                &theme.dim_style
            };
            return compose_text_row(feedback, width, style, 2);
        }
        if projection.state.screen == McpMenuScreen::Arguments
            && projection.state.load_state == McpMenuLoadState::Loading
        {
            return compose_text_row("Completing MCP argument…", width, &theme.dim_style, 2);
        }
        if !projection.state.query.is_empty() {
            let filter = format!("Filter: {}", projection.state.query_text());
            return compose_text_row(&filter, width, &theme.dim_style, 2);
        }
        if projection.state.section == McpMenuSection::Resources || projection.state.section == McpMenuSection::Prompts
        {
            if let Some(server) = projection.selected_server() {
                return compose_fact_row(theme, "Server", &server.configured_name, width);
            }
        } else if projection.state.section == McpMenuSection::Tools {
            return compose_text_row("All available servers", width, &theme.dim_style, 2);
        }
    }
    if row_index < body_start {
        return String::new();
    }
    let body_index = row_index - body_start;
    match projection.state.screen {
        McpMenuScreen::Browse => compose_browse_row(
            theme,
            projection,
            body_index,
            width,
            row_count - body_start,
            show_header,
        ),
        McpMenuScreen::Details => {
            compose_server_screen_row(theme, projection, body_index, width, row_count - body_start)
        }
        McpMenuScreen::Preview => compose_preview_row(theme, projection, body_index, width, row_count - body_start),
        McpMenuScreen::Add => compose_add_row(theme, projection, body_index, width),
        McpMenuScreen::Arguments => compose_argument_row(theme, projection, body_index, width),
        McpMenuScreen::Info => compose_info_row(theme, body_index, width),
        McpMenuScreen::Confirm if asks_in_place(projection) => {
            compose_server_screen_row(theme, projection, body_index, width, row_count - body_start)
        }
        McpMenuScreen::Confirm => compose_text_row(
            confirmation_text(projection.state.confirmation_action),
            width,
            &theme.warning_style,
            0,
        ),
    }
}

fn compose_argument_row(theme: &RenderTheme, projection: &McpMenuProjection<'_>, row_index: u16, width: u16) -> String {
    let Some(field) = projection.arguments.get(row_index as usize) else {
        return String::new();
    };
    let selected = row_index as usize == projection.state.argument_index;
    let label = format!(
        "{}{}{}",
        if selected { "> " } else { "" },
        field.name,
        if field.required { " *" } else { "" }
    );
    let value = if selected && !projection.argument_draft.is_empty() {
        projection.argument_draft
    } else {
        field.value
    };
    compose_fact_row(theme, &label, value, width)
}

fn confirmation_text(action: Option<McpMenuAction>) -> &'static str {
    match action {
        None => "Confirm this MCP action before continuing.",
        Some(McpMenuAction::Authenticate) => "Open your browser to sign in? press Enter to confirm, Esc to cancel.",
        Some(McpMenuAction::Remove) => "Remove this profile MCP server? press enter to confirm.",
        Some(McpMenuAction::Logout) => "Log out of this MCP server? press enter to confirm.",
        Some(McpMenuAction::TrustReject) => "Reject this project MCP server? press enter to confirm.",
        Some(McpMenuAction::TrustApproveAll) => "Approve all pending project MCP servers? press enter to confirm.",
        Some(McpMenuAction::TrustReset) => "Reset all project MCP choices? press enter to confirm.",
        Some(_) => "Confirm this MCP action before continuing.",
    }
}

fn compose_header(theme: &RenderTheme, projection: &McpMenuProjection<'_>, width: u16) -> String {
    let mut wide = String::new();
    wide.push_str(&theme.selected_completion_style);
    let title = format!("MCP {}", projection.servers.len());
    wide.push_str(&title);
    wide.push_str(RESET_STYLE);
    for section in [
        McpMenuSection::Servers,
        McpMenuSection::Tools,
        McpMenuSection::Resources,
        McpMenuSection::Prompts,
    ] {
        wide.push_str("  ");
        append_section_tab(theme, &mut wide, section, section == projection.state.section);
    }
    if visible_width_ignoring_ansi(&wide) <= width as usize {
        return clone_clipped(&wide, width);
    }

    let mut compact = String::new();
    compact.push_str(&theme.selected_completion_style);
    compact.push_str(&title);
    compact.push_str(RESET_STYLE);
    compact.push(' ');
    compact.push(' ');
    append_section_tab(theme, &mut compact, projection.state.section, true);
    clone_clipped(&compact, width)
}

fn append_section_tab(theme: &RenderTheme, row: &mut String, section: McpMenuSection, active: bool) {
    row.push_str(if active {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    if active {
        row.push('[');
    }
    row.push_str(match section {
        McpMenuSection::Servers => "Servers",
        McpMenuSection::Tools => "Tools",
        McpMenuSection::Resources => "Resources",
        McpMenuSection::Prompts => "Prompts",
    });
    if active {
        row.push(']');
    }
    row.push_str(RESET_STYLE);
}

fn compose_browse_row(
    theme: &RenderTheme,
    projection: &McpMenuProjection<'_>,
    body_index: u16,
    width: u16,
    visible_rows: u16,
    feedback_in_header: bool,
) -> String {
    if projection.state.load_state == McpMenuLoadState::Loading && projection.state.section != McpMenuSection::Servers {
        if body_index > 0 {
            return String::new();
        }
        return compose_text_row("Loading MCP catalog…", width, &theme.dim_style, 2);
    }
    if projection.state.load_state == McpMenuLoadState::Failed
        && projection.feedback.is_some()
        && projection.state.section != McpMenuSection::Servers
    {
        if feedback_in_header || body_index > 0 {
            return String::new();
        }
        return compose_text_row(projection.feedback.unwrap_or_default(), width, &theme.warning_style, 2);
    }
    let count = if projection.state.section == McpMenuSection::Servers {
        projection.server_list_line_count()
    } else {
        projection.item_count()
    };
    if count == 0 {
        if body_index > 0 {
            return String::new();
        }
        let text = if !projection.state.query.is_empty() {
            "No matching MCP items."
        } else {
            match projection.state.section {
                McpMenuSection::Servers => {
                    if projection.configuration_issues.is_empty() {
                        "No MCP servers configured."
                    } else {
                        "No MCP servers available; configuration errors need attention."
                    }
                }
                McpMenuSection::Tools => "No MCP tools available.",
                McpMenuSection::Resources => "No MCP resources available.",
                McpMenuSection::Prompts => "No MCP prompts available.",
            }
        };
        return compose_text_row(text, width, &theme.dim_style, 2);
    }

    let visible = visible_rows.max(1).min(count as u16) as usize;
    let servers = projection.state.section == McpMenuSection::Servers;
    let (requested_start, selected_line) = if servers {
        (
            projection.server_list_line_of(projection.state.window_start),
            projection.server_list_line_of(projection.state.selected_index),
        )
    } else {
        (projection.state.window_start, projection.state.selected_index)
    };
    let window_start = visible_window_start(requested_start, selected_line, count, visible);
    let display_index = window_start + body_index as usize;
    if display_index >= count {
        return String::new();
    }
    match projection.state.section {
        McpMenuSection::Servers => match projection.server_list_line(display_index) {
            Some(ServerListLine::Server(position)) => compose_server_row(
                theme,
                &projection.servers[position],
                position == projection.state.selected_index,
                width,
            ),
            Some(ServerListLine::Heading) => {
                let attention = projection
                    .servers
                    .len()
                    .saturating_sub(projection.attention_start.unwrap_or(0));
                compose_text_row(&format!("Needs attention {attention}"), width, &theme.dim_style, 2)
            }
            Some(ServerListLine::Blank) | None => String::new(),
        },
        McpMenuSection::Tools => projection
            .tool_at(display_index)
            .map(|tool| {
                compose_catalog_row(
                    theme,
                    tool,
                    "Tool",
                    display_index == projection.state.selected_index,
                    width,
                )
            })
            .unwrap_or_default(),
        McpMenuSection::Resources => {
            projection
                .resource_at(display_index)
                .map(|resource| {
                    let description = resource.title.as_deref().or(resource.description.as_deref()).unwrap_or(
                        if resource.is_template {
                            "Template"
                        } else {
                            &resource.name
                        },
                    );
                    compose_catalog_row(
                        theme,
                        &resource.uri,
                        description,
                        display_index == projection.state.selected_index,
                        width,
                    )
                })
                .unwrap_or_default()
        }
        McpMenuSection::Prompts => projection
            .prompt_at(display_index)
            .map(|prompt| {
                let identity = prompt.title.as_deref().unwrap_or(&prompt.name);
                let description = prompt.description.as_deref().unwrap_or("Prompt");
                compose_catalog_row(
                    theme,
                    identity,
                    description,
                    display_index == projection.state.selected_index,
                    width,
                )
            })
            .unwrap_or_default(),
    }
}

fn compose_info_row(theme: &RenderTheme, row_index: u16, width: u16) -> String {
    match row_index {
        0 => compose_fact_row(theme, "Profile config", "~/.trogonai-agent/mcp.json", width),
        1 => compose_fact_row(theme, "Project config", "<workspace>/.mcp.json", width),
        2 => compose_text_row("servers: a add · r reload · enter inspect", width, &theme.dim_style, 2),
        3 => compose_text_row("project trust: p approve all · z reset", width, &theme.dim_style, 2),
        4 => compose_text_row(
            "details: enter sign in · l logout · d remove",
            width,
            &theme.dim_style,
            2,
        ),
        5 => compose_text_row("project details: a approve · x reject", width, &theme.dim_style, 2),
        6 => compose_text_row(
            "catalogs: / filter · enter open · i insert preview",
            width,
            &theme.dim_style,
            2,
        ),
        _ => String::new(),
    }
}

fn visible_window_start(
    requested_start: usize,
    selected_index: usize,
    item_count: usize,
    visible_count: usize,
) -> usize {
    if item_count == 0 {
        return 0;
    }
    let visible = visible_count.max(1).min(item_count);
    let selected = selected_index.min(item_count - 1);
    let mut start = requested_start.min(item_count - visible);
    if selected < start {
        start = selected;
    }
    if selected >= start + visible {
        start = selected - visible + 1;
    }
    start.min(item_count - visible)
}

fn compose_catalog_row(theme: &RenderTheme, identity: &str, description: &str, selected: bool, width: u16) -> String {
    let mut row = String::new();
    if width > 4 {
        row.push_str("  ");
    }
    row.push_str(if selected {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    if width >= 76 {
        let identity_width = 34.min(width as usize - 4);
        append_terminal_safe_single_line(&mut row, identity, identity_width);
        append_spaces_to_column(&mut row, identity_width + 4);
        append_terminal_safe_single_line(&mut row, description, width as usize - identity_width - 4);
    } else {
        append_terminal_safe_single_line(&mut row, identity, width as usize - 2);
    }
    row.push_str(RESET_STYLE);
    row
}

fn compose_server_row(theme: &RenderTheme, server: &McpMenuServerRow, selected: bool, width: u16) -> String {
    let mut row = String::new();
    if width > 4 {
        row.push_str("  ");
    }
    let style: &str = if selected {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    };
    row.push_str(style);
    let name_width = if width >= 80 {
        20
    } else if width >= 56 {
        16
    } else {
        width as usize - 2
    };
    append_terminal_safe_single_line(&mut row, &server.configured_name, name_width);
    if width as usize > name_width + 4 {
        append_spaces_to_column(&mut row, name_width + 4);
        let state = server_state_label(server);
        let state_width = if width >= 80 {
            20
        } else {
            width as usize - name_width - 4
        };
        append_terminal_safe_single_line(&mut row, state, state_width);
    }
    if width >= 80 {
        append_spaces_to_column(&mut row, 46);
        let meta = server_metadata(server);
        append_terminal_safe_single_line(&mut row, &meta, width as usize - 46);
    }
    row.push_str(RESET_STYLE);
    row
}

fn server_state_label(server: &McpMenuServerRow) -> &'static str {
    if server.reloading {
        return "Reloading";
    }
    if server.workspace_admission == Some(WorkspaceAdmission::Pending) {
        return "Pending trust";
    }
    match ServerStatus::classify(server.connection, server.authentication, false) {
        ServerStatus::NeedsAuth => "Needs authentication",
        ServerStatus::Unavailable | ServerStatus::OnDemand => "Disconnected",
        ServerStatus::Disabled => "Disabled",
        ServerStatus::Connecting => "Connecting",
        ServerStatus::Ready => "Ready",
        ServerStatus::Failed => "Failed",
    }
}

fn server_metadata(server: &McpMenuServerRow) -> String {
    let source = match server.source {
        ConfigSource::Profile => "Profile",
        ConfigSource::Workspace => "Project",
        ConfigSource::Acp => "ACP",
    };
    let transport = match server.transport {
        McpTransport::Stdio => "stdio",
        McpTransport::Http => "HTTP",
        McpTransport::Sse => "SSE",
    };
    format!("{transport} · {source}")
}

enum ServerScreenRow {
    Fact(&'static str, String),
    Choice(McpMenuAction),
}

fn server_screen_rows(server: &McpMenuServerRow) -> Vec<ServerScreenRow> {
    let source = match server.source {
        ConfigSource::Profile => "Profile · ~/.trogonai-agent/mcp.json",
        ConfigSource::Workspace => "Project · .mcp.json",
        ConfigSource::Acp => "ACP session",
    };
    let policy = if server.required { "required" } else { "optional" };
    let mut rows = vec![
        ServerScreenRow::Fact("Server", server.configured_name.clone()),
        ServerScreenRow::Fact("Status", server_state_label(server).to_owned()),
        ServerScreenRow::Fact(
            "Protocol",
            server.protocol_version.as_deref().unwrap_or("unavailable").to_owned(),
        ),
        ServerScreenRow::Fact("Source", source.to_owned()),
        ServerScreenRow::Fact("Transport", format!("{} · {policy}", server.transport.label())),
        ServerScreenRow::Fact("Tools", format_optional_count(server.counts.tools)),
        ServerScreenRow::Fact("Capabilities", capability_summary(&server.counts)),
    ];
    if let Some(error) = server.failure.as_deref() {
        rows.push(ServerScreenRow::Fact("Error", error.to_owned()));
    }
    rows.extend(server.choices.iter().copied().map(ServerScreenRow::Choice));
    rows
}

fn compose_server_screen_row(
    theme: &RenderTheme,
    projection: &McpMenuProjection<'_>,
    row_index: u16,
    width: u16,
    visible_rows: u16,
) -> String {
    let Some(server) = projection.selected_server() else {
        return compose_text_row("MCP server is no longer available.", width, &theme.warning_style, 2);
    };
    let rows = server_screen_rows(server);
    let waiting = projection.selected_sign_in();
    let waiting_rows = usize::from(waiting.map_or(0, |value| sign_in_row_count(value, width)));
    let total_rows = rows.len().saturating_add(waiting_rows);
    let visible = usize::from(visible_rows).max(1);
    let start = if waiting.is_some() {
        projection.state.window_start.min(total_rows.saturating_sub(visible))
    } else {
        0
    };
    let index = start.saturating_add(usize::from(row_index));
    if let Some(waiting) = waiting {
        if index == 1 {
            return compose_text_row("Signing in", width, &theme.dim_style, 2);
        }
        if (2..2 + waiting_rows).contains(&index) {
            return compose_sign_in_row(theme, waiting, index - 2, width);
        }
    } else if total_rows > visible && usize::from(row_index) + 1 == visible && index + 1 < total_rows {
        let below = total_rows - index;
        return compose_text_row(&format!("{below} more below"), width, &theme.dim_style, 2);
    }
    let index = if index >= 2 + waiting_rows {
        index.saturating_sub(waiting_rows)
    } else {
        index
    };
    match rows.get(index) {
        None => String::new(),
        Some(ServerScreenRow::Fact(label, value)) => compose_fact_row(theme, label, value, width),
        Some(ServerScreenRow::Choice(action)) => {
            if projection.state.confirmation_action == Some(*action) && asks_in_place(projection) {
                compose_question_row(theme, projection, server, *action, width)
            } else {
                compose_text_row(action.label(), width, &theme.dim_style, 2)
            }
        }
    }
}

fn sign_in_columns(width: u16) -> usize {
    usize::from(if width > 2 { width - 2 } else { width }).max(1)
}

fn sign_in_safe_address(target: &str) -> String {
    trogonai_harness_text::terminal_link::safe_text(target)
        .chars()
        .map(|character| {
            if character.is_ascii() {
                character.to_string()
            } else {
                format!("\\u{{{:x}}}", u32::from(character))
            }
        })
        .collect()
}

fn sign_in_is_compact(waiting: McpMenuSignIn<'_>, width: u16) -> bool {
    waiting.url.is_some_and(|target| {
        trogonai_harness_text::terminal_link::WebLinkTarget::new(target).is_some()
            && sign_in_columns(width) >= SIGN_IN_LABEL.len()
    })
}

fn sign_in_row_count(waiting: McpMenuSignIn<'_>, width: u16) -> u16 {
    let Some(target) = waiting.url else {
        return 1;
    };
    if sign_in_is_compact(waiting, width) {
        return 1;
    }
    u16::try_from(
        sign_in_safe_address(target)
            .len()
            .div_ceil(sign_in_columns(width))
            .max(1),
    )
    .unwrap_or(u16::MAX)
}

fn compose_sign_in_row(theme: &RenderTheme, waiting: McpMenuSignIn<'_>, index: usize, width: u16) -> String {
    let Some(target) = waiting.url else {
        return compose_text_row("Preparing the sign-in page...", width, &theme.dim_style, 2);
    };
    let indent = if width > 2 { "  " } else { "" };
    let compact_link =
        trogonai_harness_text::terminal_link::WebLinkTarget::new(target).filter(|_| sign_in_is_compact(waiting, width));
    if let Some(target) = compact_link {
        let lead = "Waiting for sign-in: ";
        let lead = if lead.len() + SIGN_IN_LABEL.len() <= sign_in_columns(width) {
            lead
        } else {
            ""
        };
        return format!(
            "{indent}{}{}{}{RESET_STYLE}",
            theme.dim_style,
            lead,
            target.action(SIGN_IN_LABEL)
        );
    }
    let safe = sign_in_safe_address(target);
    let start = index.saturating_mul(sign_in_columns(width)).min(safe.len());
    let end = start.saturating_add(sign_in_columns(width)).min(safe.len());
    let piece = &safe[start..end];
    let body = trogonai_harness_text::terminal_link::WebLinkTarget::new(target)
        .map_or_else(|| piece.to_owned(), |target| target.action(piece));
    format!("{indent}{}{body}{RESET_STYLE}", theme.dim_style)
}

fn compose_question_row(
    theme: &RenderTheme,
    projection: &McpMenuProjection<'_>,
    server: &McpMenuServerRow,
    action: McpMenuAction,
    width: u16,
) -> String {
    let question = match action {
        McpMenuAction::Remove => {
            let file = match server.source {
                ConfigSource::Profile => "~/.trogonai-agent/mcp.json",
                ConfigSource::Workspace => ".mcp.json",
                ConfigSource::Acp => "this session",
            };
            format!("Remove {} from {file}?", server.configured_name)
        }
        _ => format!(
            "Reject {}? trogonai won't start it in this project.",
            server.configured_name
        ),
    };
    let no = projection.state.confirmation_answer == McpMenuAnswer::No;
    let (yes_style, no_style): (&str, &str) = if no {
        (&theme.dim_style, &theme.selected_completion_style)
    } else {
        (&theme.selected_completion_style, &theme.dim_style)
    };
    let mut row = String::new();
    row.push_str(&theme.selected_completion_style);
    row.push_str("› ");
    append_terminal_safe_single_line(&mut row, &question, (width as usize).saturating_sub(2 + ANSWERS_WIDTH));
    row.push_str(RESET_STYLE);
    row.push_str("   ");
    row.push_str(yes_style);
    row.push_str("yes");
    row.push_str(RESET_STYLE);
    row.push_str("  ");
    row.push_str(no_style);
    row.push_str("no");
    row.push_str(RESET_STYLE);
    row
}

fn capability_summary(counts: &CapabilityCounts) -> String {
    format!(
        "resources={} templates={} prompts={}",
        format_optional_count(counts.resources),
        format_optional_count(counts.resource_templates),
        format_optional_count(counts.prompts),
    )
}

fn format_optional_count(value: Option<usize>) -> String {
    value.map(|count| count.to_string()).unwrap_or_else(|| "?".to_owned())
}

fn compose_preview_row(
    theme: &RenderTheme,
    projection: &McpMenuProjection<'_>,
    row_index: u16,
    width: u16,
    visible_rows: u16,
) -> String {
    let text = projection.preview.unwrap_or("Loading MCP content…");
    let total_rows = preview_visual_row_count(projection.preview, width);
    let max_start = total_rows.saturating_sub(visible_rows.min(total_rows));
    let window_start = projection.state.window_start.min(max_start as usize) as u16;
    let Some(line) = preview_visual_row(text, window_start + row_index, width) else {
        return String::new();
    };
    compose_text_row(line, width, &theme.dim_style, 2)
}

/// Visual row count for one MCP preview at a terminal width.
#[must_use]
pub fn preview_visual_row_count(preview: Option<&str>, width: u16) -> u16 {
    let Some(text) = preview else {
        return 1;
    };
    let content_width = width.saturating_sub(2) as usize;
    if content_width == 0 {
        return 1;
    }
    let mut count = 0_u16;
    for line in text.split('\n') {
        if line.is_empty() {
            count = count.saturating_add(1);
            continue;
        }
        let mut remaining = line;
        while !remaining.is_empty() {
            let chunk = preview_chunk(remaining, content_width);
            count = count.saturating_add(1);
            remaining = trim_break_whitespace(&remaining[chunk.len()..]);
        }
    }
    count
}

fn preview_visual_row(text: &str, target_row: u16, width: u16) -> Option<&str> {
    let content_width = width.saturating_sub(2) as usize;
    if content_width == 0 {
        return Some("");
    }
    let mut visual_row = 0_u16;
    for line in text.split('\n') {
        if line.is_empty() {
            if visual_row == target_row {
                return Some("");
            }
            visual_row = visual_row.saturating_add(1);
            continue;
        }
        let mut remaining = line;
        while !remaining.is_empty() {
            let chunk = preview_chunk(remaining, content_width);
            if visual_row == target_row {
                return Some(chunk);
            }
            visual_row = visual_row.saturating_add(1);
            remaining = trim_break_whitespace(&remaining[chunk.len()..]);
        }
    }
    None
}

fn preview_chunk(remaining: &str, content_width: usize) -> &str {
    let chunk = prefix_by_width(remaining, content_width);
    if chunk.len() == remaining.len() {
        return chunk;
    }

    let mut last_break = None;
    let mut saw_content = false;
    let mut index = 0;
    while index < chunk.len() {
        let unit = display_unit_at(chunk, index);
        if matches!(chunk.as_bytes()[index], b' ' | b'\t') {
            if saw_content {
                last_break = Some(index);
            }
        } else {
            saw_content = true;
        }
        index += unit.byte_len();
    }
    if let Some(break_index) = last_break {
        return &remaining[..break_index];
    }
    if !chunk.is_empty() {
        return chunk;
    }

    let sequence_len = remaining
        .as_bytes()
        .first()
        .and_then(|byte| utf8_sequence_len(*byte))
        .unwrap_or(1);
    &remaining[..sequence_len.min(remaining.len())]
}

fn compose_add_row(theme: &RenderTheme, projection: &McpMenuProjection<'_>, row_index: u16, width: u16) -> String {
    let field_index = projection.state.add_field_index;
    let local = projection.state.add_transport == McpAddTransport::Local;
    let (label, value) = match row_index {
        0 => ("Transport", if local { "Local" } else { "HTTP" }),
        1 => (
            if field_index == 0 { "> Name" } else { "Name" },
            if field_index == 0 {
                projection.add_draft
            } else {
                projection.add_name
            },
        ),
        2 => (
            if field_index == 1 {
                if local { "> Command" } else { "> URL" }
            } else if local {
                "Command"
            } else {
                "URL"
            },
            if field_index == 1 {
                projection.add_draft
            } else {
                projection.add_target
            },
        ),
        3 if local => (
            if field_index == 2 { "> Arguments" } else { "Arguments" },
            if field_index == 2 {
                projection.add_draft
            } else {
                projection.add_arguments
            },
        ),
        3 => ("Scope", "Profile"),
        4 if local => ("Scope", "Profile"),
        4 => return String::new(),
        _ => return String::new(),
    };
    compose_fact_row(theme, label, value, width)
}

fn compose_fact_row(theme: &RenderTheme, label: &str, value: &str, width: u16) -> String {
    let mut row = String::new();
    row.push_str(&theme.dim_style);
    if width > 4 {
        row.push_str("  ");
    }
    let value_col = 22.min(width);
    append_terminal_safe_single_line(&mut row, label, usize::from(value_col).saturating_sub(2));
    append_spaces_to_column(&mut row, value_col as usize);
    row.push_str(&theme.selected_completion_style);
    append_terminal_safe_single_line(&mut row, value, width as usize - value_col as usize);
    row.push_str(RESET_STYLE);
    row
}

fn compose_configuration_issue_row(theme: &RenderTheme, issues: &[ConfigurationIssue], width: u16) -> String {
    let summary = if issues.len() == 1 {
        "1 project MCP configuration error. Run trogonai-agent mcp list. ".to_owned()
    } else {
        format!(
            "{} project MCP configuration errors. Run trogonai-agent mcp list. ",
            issues.len()
        )
    };
    let indent = 2.min(width as usize);
    let content_width = width as usize - indent;
    let mut row = String::from(&theme.warning_style);
    row.push_str(&" ".repeat(indent));
    let summary_width = visible_width_ignoring_ansi(&summary);
    if summary_width >= content_width {
        append_terminal_safe_single_line(&mut row, &summary, content_width);
    } else {
        row.push_str(&summary);
        append_terminal_safe_single_line(&mut row, &issues[0].message, content_width - summary_width);
    }
    row.push_str(RESET_STYLE);
    row
}

fn compose_text_row(text: &str, width: u16, style: &str, indent: usize) -> String {
    let mut row = String::new();
    row.push_str(style);
    let mut spaces = indent.min(width as usize);
    while spaces > 0 {
        row.push(' ');
        spaces -= 1;
    }
    append_terminal_safe_single_line(&mut row, text, width as usize - indent.min(width as usize));
    row.push_str(RESET_STYLE);
    row
}

fn clone_clipped(text: &str, width: u16) -> String {
    let mut row = String::new();
    append_clipped(&mut row, text, width);
    row
}

fn append_terminal_safe_single_line(row: &mut String, text: &str, width: usize) {
    let encoded = ProseDisplay::encode(text, 4096);
    append_single_line_ellipsized(row, encoded.as_str(), width);
}

#[cfg(test)]
#[path = "mcp_menu_presentation_tests.rs"]
mod tests;
