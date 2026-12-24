//! The list of MCP servers a model turn is told about.

use trogonai_harness_text::ModelScalar;

use crate::health::{AuthenticationState, ConnectionState, ServerStatus};

mod constants;
use constants::{
    CHANGE_NOTICE_FOOTER, CHANGE_NOTICE_HEADER, EMPTY_ENTRY, FOOTER, HEADER, MAX_CHANGE_NOTICE_TRANSITIONS,
    MAX_PROMPT_BYTES,
};

/// What the model is told about one server's reachability.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Availability {
    /// Connected, with its tools already discovered.
    Ready,
    /// Connecting, with its tools not yet known.
    Discovering,
    /// Not connected, but it will be started if the turn asks for it.
    AvailableOnDemand,
    /// Reachable only once somebody authenticates.
    AuthenticationRequired,
    /// Configured and switched off.
    Disabled,
    /// It tried and could not.
    Failed,
    /// Not connected and nothing will connect it.
    #[default]
    Unavailable,
}

impl Availability {
    /// The wire label written into the catalog markup.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Discovering => "discovering",
            Self::AvailableOnDemand => "available_on_demand",
            Self::AuthenticationRequired => "authentication_required",
            Self::Disabled => "disabled",
            Self::Failed => "failed",
            Self::Unavailable => "unavailable",
        }
    }
}

/// One server, as the model is told about it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerSummary {
    /// The configured alias, which the model uses to address the server.
    pub name: String,
    /// What the model is told about its reachability.
    pub availability: Availability,
    /// How many tools it has, when they have been discovered.
    pub tool_count: Option<usize>,
}

/// Every configured server, as of one moment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The servers, in whatever order they were collected.
    pub servers: Vec<ServerSummary>,
}

/// The catalog as it goes into the prompt, plus anything the person should know.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptSection {
    /// The markup handed to the model.
    pub text: String,
    /// Said only when servers were dropped to stay inside the budget.
    pub notice: Option<String>,
}

/// Reduces a server's connection and authentication state to what the model is told.
///
/// Authentication outranks everything: a server nobody has logged into is worth
/// naming as such even when the connection also failed, because that is the one
/// the person can do something about.
#[must_use]
pub const fn classify_availability(
    connection: ConnectionState,
    authentication: AuthenticationState,
    deferred_for_ask: bool,
) -> Availability {
    match ServerStatus::classify(connection, authentication, deferred_for_ask) {
        ServerStatus::Disabled => Availability::Disabled,
        ServerStatus::Connecting => Availability::Discovering,
        ServerStatus::Ready => Availability::Ready,
        ServerStatus::NeedsAuth => Availability::AuthenticationRequired,
        ServerStatus::Failed => Availability::Failed,
        ServerStatus::Unavailable => Availability::Unavailable,
        ServerStatus::OnDemand => Availability::AvailableOnDemand,
    }
}

/// What the model was last told about each server's availability, kept so
/// the next turn can be told what changed since.
///
/// A catalog taken while any server is still discovering is never recorded:
/// a pass still settling is not a change the model needs to hear about, and
/// it keeps the first settled catalog of a session quiet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AvailabilityBaseline {
    reported: Option<Vec<ReportedServer>>,
    seen_servers: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReportedServer {
    name: String,
    availability: Availability,
}

impl AvailabilityBaseline {
    /// Records `current` as what the model is now told, answering the note
    /// describing how it differs from what the model was told before, or
    /// `None` when nothing it would act on changed.
    pub fn observe(&mut self, current: &Snapshot) -> Option<String> {
        self.seen_servers |= !current.servers.is_empty();
        if current
            .servers
            .iter()
            .any(|server| server.availability == Availability::Discovering)
        {
            return None;
        }
        let notice = self
            .reported
            .as_deref()
            .and_then(|reported| render_change_notice(reported, &current.servers));
        self.reported = Some(
            current
                .servers
                .iter()
                .map(|server| ReportedServer {
                    name: server.name.clone(),
                    availability: server.availability,
                })
                .collect(),
        );
        notice
    }
}

impl AvailabilityBaseline {
    /// Whether any catalog this session observed listed a server, even one
    /// still discovering, and even if every server has since gone.
    #[must_use]
    pub fn has_seen_servers(&self) -> bool {
        self.seen_servers
    }

    /// Whether a turn whose catalog is `current` should be shown it.
    ///
    /// A session that has never had a server is told nothing about MCP: the
    /// catalog would only list `<none />` and name tools it was not given. A
    /// session that had servers keeps being told, even when the list is now
    /// empty, so the model learns they are gone rather than calling them from
    /// what it was shown before. `configured` covers a server the snapshot
    /// cannot see yet, such as one held by a connection in progress.
    #[must_use]
    pub fn tells_about(&self, current: &Snapshot, configured: bool) -> bool {
        configured || !current.servers.is_empty() || self.seen_servers
    }
}

fn render_change_notice(reported: &[ReportedServer], current: &[ServerSummary]) -> Option<String> {
    let mut lines = Vec::new();
    for server in current {
        let name = ModelScalar::encode(&server.name);
        match reported.iter().find(|entry| entry.name == server.name) {
            None => lines.push(format!(
                "  {}: added ({})\n",
                name.as_str(),
                server.availability.label()
            )),
            Some(entry) if entry.availability == server.availability => {}
            Some(entry) => lines.push(match server.tool_count {
                Some(count) => format!(
                    "  {}: {} -> {} ({count} tools)\n",
                    name.as_str(),
                    entry.availability.label(),
                    server.availability.label()
                ),
                None => format!(
                    "  {}: {} -> {}\n",
                    name.as_str(),
                    entry.availability.label(),
                    server.availability.label()
                ),
            }),
        }
    }
    for entry in reported {
        if !current.iter().any(|server| server.name == entry.name) {
            lines.push(format!("  {}: removed\n", ModelScalar::encode(&entry.name).as_str()));
        }
    }
    if lines.is_empty() {
        return None;
    }
    let omitted = lines.len().saturating_sub(MAX_CHANGE_NOTICE_TRANSITIONS);
    lines.truncate(MAX_CHANGE_NOTICE_TRANSITIONS);
    let mut notice = String::from(CHANGE_NOTICE_HEADER);
    for line in &lines {
        notice.push_str(line);
    }
    if omitted > 0 {
        let plural = if omitted == 1 { "" } else { "s" };
        notice.push_str(&format!("  and {omitted} more change{plural}\n"));
    }
    notice.push_str(CHANGE_NOTICE_FOOTER);
    Some(notice)
}

/// Renders the catalog for one model turn.
#[must_use]
pub fn render(snapshot: &Snapshot) -> PromptSection {
    render_with_limit(snapshot, MAX_PROMPT_BYTES)
}

fn render_with_limit(snapshot: &Snapshot, limit: usize) -> PromptSection {
    if snapshot.servers.is_empty() {
        if !parts_fit(limit, &[HEADER, EMPTY_ENTRY, FOOTER]) {
            return PromptSection::default();
        }
        return PromptSection {
            text: [HEADER, EMPTY_ENTRY, FOOTER].concat(),
            notice: None,
        };
    }

    let mut sorted: Vec<&ServerSummary> = snapshot.servers.iter().collect();
    sorted.sort_by(|lhs, rhs| lhs.name.cmp(&rhs.name));
    let entries: Vec<String> = sorted.into_iter().map(render_entry).collect();

    if entries_fit(limit, &entries, None) {
        return PromptSection {
            text: join_entries(&entries, None),
            notice: None,
        };
    }

    let mut retained_count = 0;
    for candidate_count in 0..=entries.len() {
        let marker = truncation_marker(entries.len() - candidate_count);
        if !entries_fit(limit, &entries[..candidate_count], Some(&marker)) {
            break;
        }
        retained_count = candidate_count;
    }

    let omitted_count = entries.len() - retained_count;
    let marker = truncation_marker(omitted_count);
    let retained = &entries[..retained_count];
    let text = if entries_fit(limit, retained, Some(&marker)) {
        join_entries(retained, Some(&marker))
    } else {
        String::new()
    };
    PromptSection {
        text,
        notice: Some(format!(
            "[context] omitted {omitted_count} MCP server{plural} from the model catalog because the fixed {limit}-byte budget was reached",
            plural = if omitted_count == 1 { "" } else { "s" },
        )),
    }
}

fn render_entry(server: &ServerSummary) -> String {
    let mut entry = String::new();
    entry.push_str("  <server name=\"");
    entry.push_str(ModelScalar::encode(&server.name).as_str());
    entry.push_str("\" state=\"");
    entry.push_str(server.availability.label());
    entry.push('"');
    if let Some(count) = server.tool_count {
        entry.push_str(" tools=\"");
        entry.push_str(&count.to_string());
        entry.push('"');
    }
    entry.push_str(" />\n");
    entry
}

fn truncation_marker(omitted_count: usize) -> String {
    format!("  <catalog_truncated omitted_count=\"{omitted_count}\" />\n")
}

fn entries_fit(limit: usize, entries: &[String], marker: Option<&str>) -> bool {
    let mut remaining = limit;
    if !consume(&mut remaining, HEADER.len()) {
        return false;
    }
    for entry in entries {
        if !consume(&mut remaining, entry.len()) {
            return false;
        }
    }
    if let Some(value) = marker
        && !consume(&mut remaining, value.len())
    {
        return false;
    }
    consume(&mut remaining, FOOTER.len())
}

fn parts_fit(limit: usize, parts: &[&str]) -> bool {
    let mut remaining = limit;
    for part in parts {
        if !consume(&mut remaining, part.len()) {
            return false;
        }
    }
    true
}

fn consume(remaining: &mut usize, bytes: usize) -> bool {
    match remaining.checked_sub(bytes) {
        Some(left) => {
            *remaining = left;
            true
        }
        None => false,
    }
}

fn join_entries(entries: &[String], marker: Option<&str>) -> String {
    let mut out = String::from(HEADER);
    for entry in entries {
        out.push_str(entry);
    }
    if let Some(value) = marker {
        out.push_str(value);
    }
    out.push_str(FOOTER);
    out
}

#[cfg(test)]
mod tests;
