//! Draws the `/usage` dashboard from a [`trogonai_harness_usage::dashboard::Snapshot`], one row at a time, the
//! way `df` prints: lowercase headers (table name bold, column labels dim),
//! numbers right-aligned under them, and the current model in bold behind a
//! `❯`. No color, in any theme. Tables are as wide as their content, never
//! stretched to the terminal; narrow terminals drop columns before clipping
//! names.

use trogonai_harness_text::is_terminal_safe;
use trogonai_harness_text::terminal::ProseDisplay;
use trogonai_harness_text::width::visible_width;
use trogonai_harness_usage::codex::{self, Share};
use trogonai_harness_usage::credential::Unavailable;
use trogonai_harness_usage::dashboard::Status;
use trogonai_harness_usage::day::UtcDay;
use trogonai_harness_usage::fetch::Failure;
use trogonai_harness_usage::grok::{self, PeriodKind};
use trogonai_harness_usage::report::{ModelRow, Scope, Totals};
use trogonai_harness_usage::view::Period;

use crate::facade::{BOLD_STYLE, RESET_STYLE, RenderTheme};
use crate::footer_render_input::UsageMenuProjection;
use crate::row_text::{append_single_line_ellipsized, append_single_line_middle_ellipsized};

mod constants;
pub use constants::MAX_MODEL_ROWS;
use constants::{
    CODEX_TOKENS_HEADER, DETAIL_PERIOD_HEADER, DETAIL_ROWS, EFFORT_BYTES, EFFORT_SOURCE_BYTES, GROK_LIMIT_HEADER,
    GUTTER, HABITS_COLUMNS, HEADING_BYTES, LABEL_BYTES, MAX_COLUMNS, MAX_LINES, MINUTES_PER_DAY, MODEL_TAIL_WIDTH,
    MS_PER_MINUTE, NAME_BYTES, PERF_HEADER_NARROW, PERF_HEADER_WIDE, PERIOD_HEADER, PROSE_BYTES, RECORD_COLUMNS,
    SCALES, SHORT_TEXT_BYTES, SPEED_BYTES, TOKENS_HEADER_NARROW, TOKENS_HEADER_WIDE, URL_BYTES, WHERE_LABEL_WIDTH,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    Heading,
    Blank,
    Message,
    PeriodHeader,
    PeriodRow(Period),
    BudgetHeader,
    BudgetRow,
    ModelHeader,
    ModelRow(usize),
    MoreRow(usize),
    NoModels,
    DetailPeriodHeader,
    DetailPeriodRow(Period),
    TokensHeader,
    TokensRow(Period),
    PerfHeader,
    PerfRow(Period),
    CodexPlanHeader,
    CodexPlanRow,
    CodexLimitHeader,
    CodexLimitRow(usize),
    CodexTokensHeader,
    CodexTokensRow(CodexSpan),
    CodexModelHeader,
    CodexModelSlot(usize),
    CodexWhereHeader,
    CodexWhereRow,
    CodexRecordHeader,
    CodexRecordRow,
    CodexHabitsHeader,
    CodexHabitsRow,
    GrokNote,
    GrokLimitHeader,
    GrokLimitRow,
    GrokProductHeader,
    GrokProductRow(usize),
    GrokPlanHeader,
    GrokPlanRow,
}

struct Lines(Vec<Line>);

impl Lines {
    fn new() -> Self {
        Self(Vec::with_capacity(MAX_LINES))
    }

    fn push(&mut self, line: Line) {
        if self.0.len() < MAX_LINES {
            self.0.push(line);
        }
    }
}

fn listed_models<'a>(p: &UsageMenuProjection<'a>) -> &'a [ModelRow] {
    p.snapshot
        .map_or(&[], |snapshot| snapshot.of(p.period).models.as_slice())
}

fn has_budget(p: &UsageMenuProjection<'_>) -> bool {
    p.snapshot.is_some_and(|snapshot| snapshot.budget().is_some())
}

fn message_only(p: &UsageMenuProjection<'_>) -> bool {
    let Some(snapshot) = p.snapshot else {
        return true;
    };
    if matches!(snapshot.status, Status::Unavailable(_)) {
        return true;
    }
    match snapshot.scope {
        Some(Scope::Codex) => return snapshot.codex.is_none(),
        Some(Scope::Grok) => return snapshot.grok.is_none(),
        _ => {}
    }
    if Period::ALL.iter().any(|&period| !snapshot.of(period).is_empty()) {
        return false;
    }
    snapshot.status != Status::Ready
}

/// A ChatGPT plan through Codex: limits instead of spend.
#[must_use]
pub fn is_codex(p: &UsageMenuProjection<'_>) -> bool {
    p.snapshot.is_some_and(|snapshot| snapshot.scope == Some(Scope::Codex))
}

/// A Grok plan: its allowance and credits instead of spend.
#[must_use]
pub fn is_grok(p: &UsageMenuProjection<'_>) -> bool {
    p.snapshot.is_some_and(|snapshot| snapshot.scope == Some(Scope::Grok))
}

/// A provider without usage reports: the completions trogonai recorded, without spend.
#[must_use]
pub fn is_local(p: &UsageMenuProjection<'_>) -> bool {
    p.snapshot.is_some_and(|snapshot| snapshot.scope == Some(Scope::Local))
}

/// A provider's plan rather than AI Gateway spend: nothing to select or open.
#[must_use]
pub fn is_plan(p: &UsageMenuProjection<'_>) -> bool {
    is_codex(p) || is_grok(p)
}

fn service_name(p: &UsageMenuProjection<'_>) -> &'static str {
    if is_codex(p) {
        "ChatGPT"
    } else if is_grok(p) {
        "Grok"
    } else if is_local(p) {
        "trogonai's local record"
    } else {
        "AI Gateway"
    }
}

/// Whether there are tables to move around in; otherwise only Esc applies.
#[must_use]
pub fn shows_tables(p: &UsageMenuProjection<'_>) -> bool {
    !message_only(p)
}

fn table_rows(p: &UsageMenuProjection<'_>) -> usize {
    2 + 4 + 1 + if has_budget(p) { 3 } else { 0 } + 1 + plan_limit_rows(p)
}

/// Rows the plan-limit table takes above a local record: its header, a row
/// per window, and the blank after it.
fn plan_limit_rows(p: &UsageMenuProjection<'_>) -> usize {
    if is_local(p) && !p.detail {
        match codex_window_count(p) {
            0 => 0,
            windows => windows + 2,
        }
    } else {
        0
    }
}

/// Rows the dashboard wants with room to spare.
#[must_use]
pub fn desired_row_count(p: &UsageMenuProjection<'_>) -> usize {
    if message_only(p) {
        return 3;
    }
    if is_codex(p) {
        return codex_rows(p, codex_sections(p, MAX_LINES));
    }
    if is_grok(p) {
        return grok_rows(grok_sections(p, MAX_LINES));
    }
    if p.detail {
        return DETAIL_ROWS;
    }
    let models = listed_models(p).len();
    if models == 0 {
        return table_rows(p) + 1;
    }
    table_rows(p) + models.min(MAX_MODEL_ROWS) + usize::from(models > MAX_MODEL_ROWS)
}

/// How many model rows fit when the dashboard gets `visible_rows`, keeping
/// one row for the "N more" line when not every model fits.
#[must_use]
pub fn visible_model_items(p: &UsageMenuProjection<'_>, visible_rows: u16) -> usize {
    if is_codex(p) {
        return codex_model_window(p, usize::from(visible_rows)).items;
    }
    let models = listed_models(p).len();
    let area = usize::from(visible_rows).saturating_sub(table_rows(p));
    if models <= area.min(MAX_MODEL_ROWS) {
        return models.max(1);
    }
    area.saturating_sub(1).clamp(1, MAX_MODEL_ROWS)
}

/// Whether Tab has periods to switch: the model and surface tables.
#[must_use]
pub fn codex_has_periods(p: &UsageMenuProjection<'_>) -> bool {
    is_codex(p) && p.snapshot.is_some_and(|snapshot| snapshot.codex_breakdown().is_some())
}

fn layout(p: &UsageMenuProjection<'_>, visible_rows: usize) -> Vec<Line> {
    let mut lines = Lines::new();
    lines.push(Line::Heading);
    lines.push(Line::Blank);
    if message_only(p) {
        lines.push(Line::Message);
        return lines.0;
    }
    if is_codex(p) {
        layout_codex(p, visible_rows, &mut lines);
        return lines.0;
    }
    if is_grok(p) {
        layout_grok(p, visible_rows, &mut lines);
        return lines.0;
    }
    if p.detail {
        lines.push(Line::DetailPeriodHeader);
        for period in Period::ALL {
            lines.push(Line::DetailPeriodRow(period));
        }
        lines.push(Line::Blank);
        lines.push(Line::TokensHeader);
        for period in Period::ALL {
            lines.push(Line::TokensRow(period));
        }
        lines.push(Line::Blank);
        lines.push(Line::PerfHeader);
        for period in Period::ALL {
            lines.push(Line::PerfRow(period));
        }
        return lines.0;
    }
    // A plan's limits answer "can I keep going" before the record answers
    // "what have I used", so they come first.
    if plan_limit_rows(p) > 0 {
        lines.push(Line::CodexLimitHeader);
        for index in 0..codex_window_count(p) {
            lines.push(Line::CodexLimitRow(index));
        }
        lines.push(Line::Blank);
    }
    lines.push(Line::PeriodHeader);
    for period in Period::ALL {
        lines.push(Line::PeriodRow(period));
    }
    lines.push(Line::Blank);
    if has_budget(p) {
        lines.push(Line::BudgetHeader);
        lines.push(Line::BudgetRow);
        lines.push(Line::Blank);
    }
    lines.push(Line::ModelHeader);
    let models = listed_models(p).len();
    if models == 0 {
        lines.push(Line::NoModels);
        return lines.0;
    }
    let visible = visible_model_items(p, u16::try_from(visible_rows).unwrap_or(u16::MAX));
    let start = p.model_window_start.min(models.saturating_sub(visible));
    let end = (start + visible).min(models);
    for index in start..end {
        lines.push(Line::ModelRow(index));
    }
    if end < models {
        lines.push(Line::MoreRow(end));
    }
    lines.0
}

fn layout_codex(p: &UsageMenuProjection<'_>, visible_rows: usize, lines: &mut Lines) {
    let sections = codex_sections(p, visible_rows);
    if codex_profile(p).is_some() {
        lines.push(Line::CodexTokensHeader);
        for span in CodexSpan::ALL {
            lines.push(Line::CodexTokensRow(span));
        }
        lines.push(Line::Blank);
    }
    if sections.model_table {
        lines.push(Line::CodexModelHeader);
        for slot in 0..sections.model_rows {
            lines.push(Line::CodexModelSlot(slot));
        }
        lines.push(Line::Blank);
    }
    if sections.surfaces {
        lines.push(Line::CodexWhereHeader);
        lines.push(Line::CodexWhereRow);
        lines.push(Line::Blank);
    }
    if sections.record {
        lines.push(Line::CodexRecordHeader);
        lines.push(Line::CodexRecordRow);
        lines.push(Line::Blank);
    }
    if sections.habits {
        lines.push(Line::CodexHabitsHeader);
        lines.push(Line::CodexHabitsRow);
        lines.push(Line::Blank);
    }
    lines.push(Line::CodexPlanHeader);
    lines.push(Line::CodexPlanRow);
    let windows = codex_window_count(p);
    if windows > 0 {
        lines.push(Line::Blank);
        lines.push(Line::CodexLimitHeader);
        for index in 0..windows {
            lines.push(Line::CodexLimitRow(index));
        }
    }
}

fn layout_grok(p: &UsageMenuProjection<'_>, visible_rows: usize, lines: &mut Lines) {
    let sections = grok_sections(p, visible_rows);
    if sections.note {
        lines.push(Line::GrokNote);
        lines.push(Line::Blank);
    }
    if sections.limit {
        lines.push(Line::GrokLimitHeader);
        lines.push(Line::GrokLimitRow);
        lines.push(Line::Blank);
    }
    if sections.products > 0 {
        lines.push(Line::GrokProductHeader);
        for index in 0..sections.products {
            lines.push(Line::GrokProductRow(index));
        }
        lines.push(Line::Blank);
    }
    lines.push(Line::GrokPlanHeader);
    lines.push(Line::GrokPlanRow);
}

/// Composes one dashboard row, never wider than `width` columns.
#[must_use]
pub fn compose_row(
    theme: &RenderTheme,
    p: &UsageMenuProjection<'_>,
    row_index: u16,
    visible_rows: u16,
    width: u16,
) -> String {
    let lines = layout(p, usize::from(visible_rows));
    let Some(&line) = lines.get(usize::from(row_index)) else {
        return String::new();
    };
    if row_index >= visible_rows {
        return String::new();
    }
    let limit = usize::from(width);
    let dim: &str = &theme.dim_style;
    match line {
        Line::Heading => compose_heading(dim, p, limit),
        Line::Blank => String::new(),
        Line::Message => compose_message(dim, p, limit),
        Line::PeriodHeader => compose_cells(dim, &PERIOD_HEADER, Kind::Header, limit),
        Line::PeriodRow(period) => compose_period_row(dim, p, period, limit),
        Line::BudgetHeader => compose_budget_header(dim, limit),
        Line::BudgetRow => compose_budget_row(dim, p, limit),
        Line::ModelHeader => compose_model_header(dim, p, limit),
        Line::ModelRow(index) => compose_model_row(dim, p, index, limit),
        Line::MoreRow(first) => compose_more_row(dim, p, first, limit),
        Line::NoModels => compose_text_row(no_models_text(p.period), limit, dim, 2),
        Line::DetailPeriodHeader => compose_cells(dim, &DETAIL_PERIOD_HEADER, Kind::Header, limit),
        Line::DetailPeriodRow(period) => compose_detail_period_row(dim, p, period, limit),
        Line::TokensHeader => compose_cells(dim, tokens_header(limit), Kind::Header, limit),
        Line::TokensRow(period) => compose_tokens_row(dim, p, period, limit),
        Line::PerfHeader => compose_cells(dim, perf_header(limit), Kind::Header, limit),
        Line::PerfRow(period) => compose_perf_row(dim, p, period, limit),
        Line::CodexPlanHeader => compose_codex_plan_header(dim, p, limit),
        Line::CodexPlanRow => compose_codex_plan_row(dim, p, limit),
        Line::CodexLimitHeader => compose_codex_limit_header(dim, p, limit),
        Line::CodexLimitRow(index) => compose_codex_limit_row(dim, p, index, limit),
        Line::CodexTokensHeader => compose_cells(dim, &CODEX_TOKENS_HEADER, Kind::Header, limit),
        Line::CodexTokensRow(span) => compose_codex_tokens_row(dim, p, span, limit),
        Line::CodexModelHeader => compose_codex_model_header(dim, p, limit),
        Line::CodexModelSlot(slot) => compose_codex_model_line(dim, p, slot, usize::from(visible_rows), limit),
        Line::CodexWhereHeader => compose_codex_where(dim, p, Kind::Header, limit),
        Line::CodexWhereRow => compose_codex_where(dim, p, Kind::Data, limit),
        Line::CodexRecordHeader => compose_columns(dim, &RECORD_COLUMNS, None, limit),
        Line::CodexRecordRow => compose_codex_record_row(dim, p, limit),
        Line::CodexHabitsHeader => compose_columns(dim, &HABITS_COLUMNS, None, limit),
        Line::CodexHabitsRow => compose_codex_habits_row(dim, p, limit),
        Line::GrokNote => compose_grok_note(dim, p, limit),
        Line::GrokLimitHeader => compose_cells(dim, &GROK_LIMIT_HEADER, Kind::Header, limit),
        Line::GrokLimitRow => compose_grok_limit_row(dim, p, limit),
        Line::GrokProductHeader => compose_grok_product_header(dim, p, limit),
        Line::GrokProductRow(index) => compose_grok_product_row(dim, p, index, limit),
        Line::GrokPlanHeader => compose_grok_plan_header(dim, p, limit),
        Line::GrokPlanRow => compose_grok_plan_row(dim, p, limit),
    }
}

#[derive(Clone, Copy, Debug)]
struct Cell<'a> {
    text: &'a str,
    width: usize,
    left: bool,
}

impl<'a> Cell<'a> {
    const fn right(text: &'a str, width: usize) -> Self {
        Self {
            text,
            width,
            left: false,
        }
    }

    const fn left(text: &'a str, width: usize) -> Self {
        Self {
            text,
            width,
            left: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// The first cell (the table name) bold, the column labels dim.
    Header,
    /// More column labels on the same header row: all dim.
    HeaderLabels,
    Data,
}

fn compose_cells(dim: &str, cells: &[Cell<'_>], kind: Kind, limit: usize) -> String {
    let mut row = String::new();
    append_cells(dim, &mut row, cells, kind, 0, limit);
    row
}

fn append_cells(dim: &str, row: &mut String, cells: &[Cell<'_>], kind: Kind, used_start: usize, limit: usize) -> usize {
    let mut used = used_start;
    for (index, cell) in cells.iter().enumerate() {
        if used + cell.width > limit {
            break;
        }
        let pad = cell.width.saturating_sub(visible_width(cell.text));
        let style = match kind {
            Kind::Header if index == 0 => BOLD_STYLE,
            Kind::Header | Kind::HeaderLabels => dim,
            Kind::Data => "",
        };
        if !cell.left {
            push_spaces(row, pad);
        }
        row.push_str(style);
        row.push_str(cell.text);
        if !style.is_empty() {
            row.push_str(RESET_STYLE);
        }
        if cell.left {
            push_spaces(row, pad);
        }
        used += cell.width;
    }
    used
}

fn push_spaces(row: &mut String, count: usize) {
    row.extend(std::iter::repeat_n(' ', count));
}

fn cells_width(cells: &[Cell<'_>]) -> usize {
    cells.iter().map(|cell| cell.width).sum()
}

/// Network and credential text on one line, with `?` for anything trogonai would
/// escape on a terminal: control bytes, C1 controls, bidi and zero-width
/// characters, invalid UTF-8. Cuts only between characters.
fn safe_text(text: &str, max_bytes: usize) -> String {
    safe_text_within(text.as_bytes(), max_bytes)
}

fn safe_text_within(text: &[u8], max_bytes: usize) -> String {
    let mut out = String::new();
    let mut at = 0;
    while at < text.len() {
        let len = utf8_sequence_length(text[at]);
        let end = (at + len).min(text.len());
        let piece = &text[at..end];
        let kept = (piece.len() == len && is_terminal_safe(piece))
            .then(|| std::str::from_utf8(piece).ok())
            .flatten();
        let needed = kept.map_or(1, str::len);
        if out.len() + needed > max_bytes {
            break;
        }
        match kept {
            Some(scalar) => out.push_str(scalar),
            None => out.push('?'),
        }
        at = end;
    }
    out
}

const fn utf8_sequence_length(first: u8) -> usize {
    match first {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    }
}

fn compose_text_row(text: &str, width: usize, style: &str, indent: usize) -> String {
    let mut row = String::from(style);
    let indent = indent.min(width);
    push_spaces(&mut row, indent);
    let encoded = ProseDisplay::encode(text, PROSE_BYTES);
    append_single_line_ellipsized(&mut row, encoded.as_str(), width - indent);
    row.push_str(RESET_STYLE);
    row
}

fn compose_heading(dim: &str, p: &UsageMenuProjection<'_>, limit: usize) -> String {
    const PREFIX_WIDTH: usize = "usage: ".len();
    const MIN_LEFT: usize = 12;
    let left = heading_left(p);
    let status = heading_status(p);
    let status_width = visible_width(&status);
    let show_status = status_width > 0 && PREFIX_WIDTH + MIN_LEFT + 2 + status_width <= limit;
    let left_room = if show_status {
        limit - PREFIX_WIDTH - 2 - status_width
    } else {
        limit.saturating_sub(PREFIX_WIDTH)
    };

    let mut row = format!("{BOLD_STYLE}usage:{RESET_STYLE} ");
    let left_start = row.len();
    append_single_line_middle_ellipsized(&mut row, &left, left_room);
    if show_status {
        let used = PREFIX_WIDTH + visible_width(&row[left_start..]);
        push_spaces(&mut row, limit.saturating_sub(used + status_width));
        let failed = p
            .snapshot
            .is_some_and(|snapshot| matches!(snapshot.status, Status::Failed(_)));
        if failed {
            row.push_str(&status);
        } else {
            row.push_str(dim);
            row.push_str(&status);
            row.push_str(RESET_STYLE);
        }
    }
    row
}

fn heading_left(p: &UsageMenuProjection<'_>) -> String {
    let Some(snapshot) = p.snapshot else {
        return "AI Gateway".to_owned();
    };
    if let Status::Unavailable(reason) = snapshot.status {
        return match reason {
            Unavailable::NoGatewaySignIn => "not signed in to AI Gateway",
            Unavailable::NoTeam => "trogonai-agent login has no team",
            Unavailable::UnsupportedProvider => "this provider's usage isn't shown yet",
            Unavailable::RefreshNeeded => "the sign-in needs a refresh",
        }
        .to_owned();
    }
    if p.detail {
        let models = listed_models(p);
        if let Some(model) = models.get(p.selected_model) {
            return format!(
                "{}, model {} of {}",
                safe_text(&model.model, NAME_BYTES),
                p.selected_model + 1,
                models.len()
            );
        }
    }
    if snapshot.label.is_empty() {
        return "AI Gateway".to_owned();
    }
    if let Some(name) = codex_profile(p).and_then(|profile| profile.name.as_deref()) {
        return format!(
            "{}, {}",
            safe_text(&snapshot.label, LABEL_BYTES),
            safe_text(name, SHORT_TEXT_BYTES)
        );
    }
    safe_text(&snapshot.label, HEADING_BYTES)
}

fn heading_status(p: &UsageMenuProjection<'_>) -> String {
    let Some(snapshot) = p.snapshot else {
        return "fetching…".to_owned();
    };
    let ago = snapshot
        .fetched_at()
        .map(|at| ago_text(snapshot.now.as_millis().saturating_sub(at.as_millis())));
    match snapshot.status {
        Status::Fetching if message_only(p) => "fetching…".to_owned(),
        Status::Fetching => "updating…".to_owned(),
        Status::Ready if is_local(p) => "recorded on this machine".to_owned(),
        Status::Ready => ago.map_or_else(|| "nothing fetched today".to_owned(), |ago| format!("updated {ago}")),
        Status::Failed(failure) => {
            let failure = failure_text(p, failure);
            match ago {
                Some(ago) => format!("{failure}, last updated {ago}"),
                None => failure,
            }
        }
        Status::Unavailable(_) => String::new(),
    }
}

/// `just now`, `2m ago`, `3h ago`, `2d ago`.
fn ago_text(elapsed_ms: i64) -> String {
    let minutes = elapsed_ms.max(0).div_euclid(MS_PER_MINUTE);
    if minutes < 1 {
        "just now".to_owned()
    } else if minutes < 60 {
        format!("{minutes}m ago")
    } else if minutes < MINUTES_PER_DAY {
        format!("{}h ago", minutes / 60)
    } else {
        format!("{}d ago", minutes / MINUTES_PER_DAY)
    }
}

fn failure_text(p: &UsageMenuProjection<'_>, failure: Failure) -> String {
    let service = service_name(p);
    match failure {
        Failure::Network => format!("couldn't reach {service}"),
        Failure::Refused => format!("{service} refused this sign-in"),
        Failure::NotAvailable if is_plan(p) => "usage isn't available for this plan".to_owned(),
        Failure::NotAvailable => "usage reports aren't available for this team".to_owned(),
        Failure::RateLimited => "rate limited, try again shortly".to_owned(),
        Failure::Server => format!("{service} error"),
        Failure::BadResponse => format!("unexpected {service} response"),
        Failure::Cache => "couldn't save the usage cache".to_owned(),
        Failure::Ledger => format!("couldn't read {service}"),
    }
}

fn compose_message(dim: &str, p: &UsageMenuProjection<'_>, limit: usize) -> String {
    let text = match p.snapshot.map(|snapshot| snapshot.status) {
        None => "fetching usage from AI Gateway".to_owned(),
        Some(Status::Unavailable(reason)) => match reason {
            Unavailable::NoGatewaySignIn => "(use /login, or set AI_GATEWAY_API_KEY)",
            Unavailable::NoTeam => "(use /login to pick a team)",
            Unavailable::UnsupportedProvider => "(use /provider and pick AI Gateway to see AI Gateway usage)",
            Unavailable::RefreshNeeded => "(send a message to renew it, then reopen /usage)",
        }
        .to_owned(),
        Some(Status::Fetching) => format!("fetching usage from {}", service_name(p)),
        Some(Status::Failed(_)) => "(press r to retry)".to_owned(),
        Some(Status::Ready) => "no usage yet".to_owned(),
    };
    compose_text_row(&text, limit, dim, 2)
}

const fn no_models_text(period: Period) -> &'static str {
    match period {
        Period::Today => "no usage today (UTC)",
        Period::Days7 => "no usage in the last 7 days",
        Period::Month => "no usage this month",
    }
}

fn compose_period_row(dim: &str, p: &UsageMenuProjection<'_>, period: Period, limit: usize) -> String {
    let Some(snapshot) = p.snapshot else {
        return String::new();
    };
    let totals = snapshot.of(period).totals;
    let spent = spent(p, totals.total_cost);
    let requests = grouped(totals.request_count);
    let tokens = compact(totals.total_tokens());
    let cells = [
        Cell::left(period.label(), 8),
        Cell::right(&spent, 11),
        Cell::right(&requests, 10),
        Cell::right(&tokens, 8),
    ];
    compose_cells(dim, &cells, Kind::Data, limit)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BudgetColumns {
    Full,
    NoResets,
    Small,
}

impl BudgetColumns {
    const fn fitting(limit: usize) -> Self {
        if limit >= 55 {
            Self::Full
        } else if limit >= 47 {
            Self::NoResets
        } else {
            Self::Small
        }
    }

    fn compose(self, dim: &str, full: &[Cell<'_>; 7], kind: Kind, limit: usize) -> String {
        match self {
            Self::Full => compose_cells(dim, full, kind, limit),
            Self::NoResets => compose_cells(dim, &full[..5], kind, limit),
            Self::Small => compose_cells(dim, &[full[0], full[2], full[3], full[4]], kind, limit),
        }
    }
}

fn compose_budget_header(dim: &str, limit: usize) -> String {
    let full = [
        Cell::left("budget", 6),
        Cell::right("size", 12),
        Cell::right("used", 11),
        Cell::right("avail", 12),
        Cell::right("use%", 6),
        Cell::right("", 2),
        Cell::left("resets", 6),
    ];
    BudgetColumns::fitting(limit).compose(dim, &full, Kind::Header, limit)
}

fn compose_budget_row(dim: &str, p: &UsageMenuProjection<'_>, limit: usize) -> String {
    let Some(snapshot) = p.snapshot else {
        return String::new();
    };
    let Some(budget) = snapshot.budget() else {
        return String::new();
    };
    let pct = if budget.limit > 0.0 {
        (budget.spent / budget.limit * 100.0).round().min(999.0) as u64
    } else {
        0
    };
    let size = money(budget.limit);
    let used = money(budget.spent);
    let avail = money((budget.limit - budget.spent).max(0.0));
    let pct = format!("{pct}%");
    let resets = snapshot.budget_reset_day().map_or_else(|| "-".to_owned(), short_day);
    let full = [
        Cell::left("user", 6),
        Cell::right(&size, 12),
        Cell::right(&used, 11),
        Cell::right(&avail, 12),
        Cell::right(&pct, 6),
        Cell::right("", 2),
        Cell::left(&resets, 6),
    ];
    BudgetColumns::fitting(limit).compose(dim, &full, Kind::Data, limit)
}

/// `nov 1`.
fn short_day(day: UtcDay) -> String {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let date = day.month_day();
    let month = MONTHS
        .get(usize::from(date.month).saturating_sub(1))
        .copied()
        .unwrap_or("");
    format!("{month} {}", date.day)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModelColumns {
    Full,
    NoShare,
    Small,
}

impl ModelColumns {
    const fn width(self) -> usize {
        match self {
            Self::Full => 11 + 8 + 10 + 8,
            Self::NoShare => 11 + 10 + 8,
            Self::Small => 11 + 10,
        }
    }

    fn cells<'a>(self, spent: &'a str, share: &'a str, requests: &'a str, tokens: &'a str) -> Vec<Cell<'a>> {
        let spent = Cell::right(spent, 11);
        match self {
            Self::Full => vec![
                spent,
                Cell::right(share, 8),
                Cell::right(requests, 10),
                Cell::right(tokens, 8),
            ],
            Self::NoShare => vec![spent, Cell::right(requests, 10), Cell::right(tokens, 8)],
            Self::Small => vec![spent, Cell::right(requests, 10)],
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ModelLayout {
    columns: ModelColumns,
    name_width: usize,
}

/// The name column is as wide as the longest listed name (or the header), so
/// the table never stretches; share, then tokens, give way first.
fn model_layout(p: &UsageMenuProjection<'_>, limit: usize) -> ModelLayout {
    let name_width = listed_models(p)
        .iter()
        .map(|model| visible_width(&safe_text(&model.model, NAME_BYTES)))
        .fold(visible_width(&model_header_text(p.period)), usize::max);
    let room = limit.saturating_sub(GUTTER);
    [ModelColumns::Full, ModelColumns::NoShare, ModelColumns::Small]
        .into_iter()
        .find(|columns| name_width + columns.width() <= room)
        .map_or(
            ModelLayout {
                columns: ModelColumns::Small,
                name_width: room.saturating_sub(ModelColumns::Small.width()).max(8),
            },
            |columns| ModelLayout { columns, name_width },
        )
}

fn model_header_text(period: Period) -> String {
    format!("model ({})", period.label())
}

fn compose_model_header(dim: &str, p: &UsageMenuProjection<'_>, limit: usize) -> String {
    let layout = model_layout(p, limit);
    let header = model_header_text(p.period);
    let numbers = layout.columns.cells("spent", "share", "requests", "tokens");
    let mut row = String::new();
    push_spaces(&mut row, GUTTER);
    let name = [Cell::left(&header, layout.name_width)];
    let used = append_cells(dim, &mut row, &name, Kind::Header, GUTTER, limit);
    append_cells(dim, &mut row, &numbers, Kind::HeaderLabels, used, limit);
    row
}

fn period_total_cost(p: &UsageMenuProjection<'_>, period: Period) -> f64 {
    p.snapshot.map_or(0.0, |snapshot| snapshot.of(period).totals.total_cost)
}

fn compose_model_row(dim: &str, p: &UsageMenuProjection<'_>, index: usize, limit: usize) -> String {
    let Some(model) = listed_models(p).get(index) else {
        return String::new();
    };
    let total = period_total_cost(p, p.period);
    let layout = model_layout(p, limit);
    let spent = spent(p, model.totals.total_cost);
    let share = optional_percent(share_of(model.totals.total_cost, total));
    let requests = grouped(model.totals.request_count);
    let tokens = compact(model.totals.total_tokens());
    let numbers = layout.columns.cells(&spent, &share, &requests, &tokens);
    let selected = index == p.selected_model;
    let mut row = String::new();
    if selected {
        row.push_str(BOLD_STYLE);
        row.push_str("❯ ");
    } else {
        push_spaces(&mut row, GUTTER);
    }
    append_name(&mut row, &model.model, layout.name_width);
    append_cells(dim, &mut row, &numbers, Kind::Data, GUTTER + layout.name_width, limit);
    if selected {
        row.push_str(RESET_STYLE);
    }
    row
}

fn append_name(row: &mut String, name: &str, name_width: usize) {
    let safe = safe_text(name, NAME_BYTES);
    let start = row.len();
    append_single_line_middle_ellipsized(row, &safe, name_width);
    let shown = visible_width(&row[start..]);
    push_spaces(row, name_width.saturating_sub(shown));
}

fn compose_more_row(dim: &str, p: &UsageMenuProjection<'_>, first: usize, limit: usize) -> String {
    let models = listed_models(p);
    let mut sum = Totals::default();
    for model in models.get(first..).unwrap_or_default() {
        sum.add(&model.totals);
    }
    let total = period_total_cost(p, p.period);
    let layout = model_layout(p, limit);
    let label = format!("{} more", models.len().saturating_sub(first));
    let spent = spent(p, sum.total_cost);
    let share = optional_percent(share_of(sum.total_cost, total));
    let requests = grouped(sum.request_count);
    let tokens = compact(sum.total_tokens());
    let numbers = layout.columns.cells(&spent, &share, &requests, &tokens);
    let mut row = String::from(dim);
    push_spaces(&mut row, GUTTER);
    append_name(&mut row, &label, layout.name_width);
    append_cells(dim, &mut row, &numbers, Kind::Data, GUTTER + layout.name_width, limit);
    row.push_str(RESET_STYLE);
    row
}

fn selected_name<'a>(p: &UsageMenuProjection<'a>) -> Option<&'a str> {
    listed_models(p).get(p.selected_model).map(|model| model.model.as_str())
}

/// The selected model's row for `period`, or `None` when it had no usage then.
fn detail_row<'a>(p: &UsageMenuProjection<'a>, period: Period) -> Option<&'a ModelRow> {
    let name = selected_name(p)?;
    p.snapshot?.of(period).models.iter().find(|model| model.model == name)
}

fn compose_detail_period_row(dim: &str, p: &UsageMenuProjection<'_>, period: Period, limit: usize) -> String {
    let row = detail_row(p, period);
    let total = period_total_cost(p, period);
    let spent = row.map_or_else(dash, |r| spent(p, r.totals.total_cost));
    let share = row.map_or_else(dash, |r| optional_percent(share_of(r.totals.total_cost, total)));
    let requests = row.map_or_else(dash, |r| grouped(r.totals.request_count));
    let tokens = row.map_or_else(dash, |r| compact(r.totals.total_tokens()));
    let cells = [
        Cell::left(period.label(), 8),
        Cell::right(&spent, 11),
        Cell::right(&share, 8),
        Cell::right(&requests, 10),
        Cell::right(&tokens, 8),
    ];
    compose_cells(dim, &cells, Kind::Data, limit)
}

fn dash() -> String {
    "-".to_owned()
}

/// A local record shows spend only when its provider reported a charge:
/// a zero there means nothing was reported, not that nothing was billed.
fn spent(p: &UsageMenuProjection<'_>, cost: f64) -> String {
    if is_local(p) && cost <= 0.0 {
        dash()
    } else {
        money(cost)
    }
}

fn tokens_header(limit: usize) -> &'static [Cell<'static>; 6] {
    if limit >= cells_width(&TOKENS_HEADER_WIDE) {
        &TOKENS_HEADER_WIDE
    } else {
        &TOKENS_HEADER_NARROW
    }
}

fn compose_tokens_row(dim: &str, p: &UsageMenuProjection<'_>, period: Period, limit: usize) -> String {
    let header = tokens_header(limit);
    let values = detail_row(p, period).map(|r| {
        [
            r.totals.input_tokens,
            r.totals.output_tokens,
            r.totals.reasoning_tokens,
            r.totals.cache_read_tokens,
            r.totals.cache_write_tokens,
        ]
        .map(compact)
    });
    let texts: [&str; 5] = match &values {
        Some(values) => [&values[0], &values[1], &values[2], &values[3], &values[4]],
        None => ["-"; 5],
    };
    let mut cells = vec![Cell::left(period.label(), header[0].width)];
    cells.extend(
        texts
            .iter()
            .zip(&header[1..])
            .map(|(text, column)| Cell::right(text, column.width)),
    );
    compose_cells(dim, &cells, Kind::Data, limit)
}

fn perf_header(limit: usize) -> &'static [Cell<'static>; 5] {
    if limit >= cells_width(&PERF_HEADER_WIDE) {
        &PERF_HEADER_WIDE
    } else {
        &PERF_HEADER_NARROW
    }
}

fn compose_perf_row(dim: &str, p: &UsageMenuProjection<'_>, period: Period, limit: usize) -> String {
    let header = perf_header(limit);
    let totals = detail_row(p, period).map(|r| r.totals);
    let hit = optional_percent(totals.and_then(|t| t.cache_hit_pct()));
    let ttft = duration(totals.and_then(|t| t.p90_ttft_ms()));
    let tps = totals
        .and_then(|t| t.p90_tps())
        .map_or_else(dash, |tps| format!("{tps:.0}"));
    let errors = optional_percent(totals.and_then(|t| t.error_pct()));
    let cells = [
        Cell::left(period.label(), header[0].width),
        Cell::right(&hit, header[1].width),
        Cell::right(&ttft, header[2].width),
        Cell::right(&tps, header[3].width),
        Cell::right(&errors, header[4].width),
    ];
    compose_cells(dim, &cells, Kind::Data, limit)
}

fn codex_usage<'a>(p: &UsageMenuProjection<'a>) -> Option<&'a codex::Usage> {
    p.snapshot?.codex.as_ref().map(|stamped| &stamped.value)
}

/// The limits the limit table draws: a ChatGPT plan's, or the plan limits a
/// configured provider reported beside the runtime's own record.
fn limit_list<'a>(p: &UsageMenuProjection<'a>) -> &'a [codex::Limit] {
    if let Some(usage) = codex_usage(p) {
        return &usage.limits;
    }
    if is_local(p)
        && let Some(stamped) = p.snapshot.and_then(|snapshot| snapshot.plan_limits.as_ref())
    {
        return &stamped.value;
    }
    &[]
}

fn codex_window_count(p: &UsageMenuProjection<'_>) -> usize {
    limit_list(p)
        .iter()
        .map(|limit| usize::from(limit.primary.is_some()) + usize::from(limit.secondary.is_some()))
        .sum()
}

/// The `index`-th window: each limit's primary, then its secondary.
fn codex_window_at<'a>(p: &UsageMenuProjection<'a>, index: usize) -> Option<(&'a codex::Limit, &'a codex::Window)> {
    limit_list(p)
        .iter()
        .flat_map(|limit| {
            [limit.primary.as_ref(), limit.secondary.as_ref()]
                .into_iter()
                .flatten()
                .map(move |window| (limit, window))
        })
        .nth(index)
}

fn codex_plan_width(p: &UsageMenuProjection<'_>) -> usize {
    codex_usage(p).map_or(10, |usage| (visible_width(&usage.plan) + 2).clamp(10, 24))
}

fn compose_codex_plan_header(dim: &str, p: &UsageMenuProjection<'_>, limit: usize) -> String {
    let cells = [
        Cell::left("plan", codex_plan_width(p)),
        Cell::right("credits", 11),
        Cell::right("spend limit", 14),
    ];
    compose_cells(dim, &cells, Kind::Header, limit)
}

fn compose_codex_plan_row(dim: &str, p: &UsageMenuProjection<'_>, limit: usize) -> String {
    let Some(usage) = codex_usage(p) else {
        return String::new();
    };
    let plan_width = codex_plan_width(p);
    let plan = safe_text(&usage.plan, SHORT_TEXT_BYTES);
    let credits = match &usage.credits {
        None => "-".to_owned(),
        Some(credits) if credits.unlimited => "unlimited".to_owned(),
        Some(credits) => match &credits.balance {
            Some(balance) => safe_text(balance, SHORT_TEXT_BYTES),
            None if credits.has_credits => "yes".to_owned(),
            None => "none".to_owned(),
        },
    };
    let cells = [
        Cell::left(
            trogonai_harness_text::boundary::prefix_by_bytes(&plan, plan_width - 1),
            plan_width,
        ),
        Cell::right(trogonai_harness_text::boundary::prefix_by_bytes(&credits, 10), 11),
        Cell::right(
            if usage.spend_limit_reached {
                "reached"
            } else {
                "not reached"
            },
            14,
        ),
    ];
    compose_cells(dim, &cells, Kind::Data, limit)
}

/// As wide as the longest limit name, plus room between columns.
fn codex_name_width(p: &UsageMenuProjection<'_>) -> usize {
    limit_list(p)
        .iter()
        .map(|limit| visible_width(&limit.name))
        .max()
        .unwrap_or(0)
        .max("limit".len())
        .min(32)
        + 2
}

fn compose_codex_limit_header(dim: &str, p: &UsageMenuProjection<'_>, limit: usize) -> String {
    let cells = [
        Cell::left("limit", codex_name_width(p)),
        Cell::right("window", 6),
        Cell::right("used", 7),
        Cell::right("", 2),
        Cell::left("resets", 10),
    ];
    compose_cells(dim, &cells, Kind::Header, limit)
}

fn compose_codex_limit_row(dim: &str, p: &UsageMenuProjection<'_>, index: usize, limit: usize) -> String {
    let (Some((codex_limit, window)), Some(snapshot)) = (codex_window_at(p, index), p.snapshot) else {
        return String::new();
    };
    let name_width = codex_name_width(p);
    let name = safe_text(&codex_limit.name, SHORT_TEXT_BYTES);
    let length = window_length(window.window_seconds);
    let used = format!("{:.0}%", window.used_percent);
    let resets = window
        .resets_at_ms
        .map_or_else(dash, |at| resets_in(at.saturating_sub(snapshot.now.as_millis())));
    let cells = [
        Cell::left(
            trogonai_harness_text::boundary::prefix_by_bytes(&name, name_width - 2),
            name_width,
        ),
        Cell::right(&length, 6),
        Cell::right(&used, 7),
        Cell::right("", 2),
        Cell::left(&resets, 10),
    ];
    compose_cells(dim, &cells, Kind::Data, limit)
}

fn grok_usage<'a>(p: &UsageMenuProjection<'a>) -> Option<&'a grok::Usage> {
    p.snapshot?.grok.as_ref().map(|stamped| &stamped.value)
}

#[derive(Clone, Copy, Debug, Default)]
struct GrokSections {
    note: bool,
    limit: bool,
    products: usize,
}

fn grok_rows(sections: GrokSections) -> usize {
    let mut rows = 2 + 2;
    if sections.note {
        rows += 2;
    }
    if sections.limit {
        rows += 3;
    }
    if sections.products > 0 {
        rows += 2 + sections.products;
    }
    rows
}

/// A team's usage page or missing billing replaces the limit and product
/// tables. A short terminal drops the products; the plan stays.
fn grok_sections(p: &UsageMenuProjection<'_>, visible_rows: usize) -> GrokSections {
    let Some(usage) = grok_usage(p) else {
        return GrokSections::default();
    };
    if grok_team_url(usage).is_some() || !usage.has_billing() {
        return GrokSections {
            note: true,
            ..GrokSections::default()
        };
    }
    let mut sections = GrokSections {
        note: false,
        limit: usage.used_percent.is_some(),
        products: usage.products.len(),
    };
    if grok_rows(sections) > visible_rows {
        sections.products = 0;
    }
    sections
}

fn grok_team_url(usage: &grok::Usage) -> Option<&str> {
    usage.settings.as_ref()?.usage_url.as_deref()
}

fn compose_grok_note(dim: &str, p: &UsageMenuProjection<'_>, limit: usize) -> String {
    let Some(usage) = grok_usage(p) else {
        return String::new();
    };
    let text = grok_team_url(usage).map_or_else(
        || "no billing data for this plan".to_owned(),
        |url| format!("usage is managed by your team: {}", safe_text(url, URL_BYTES)),
    );
    compose_text_row(&text, limit, dim, 2)
}

fn compose_grok_limit_row(dim: &str, p: &UsageMenuProjection<'_>, limit: usize) -> String {
    let (Some(usage), Some(snapshot)) = (grok_usage(p), p.snapshot) else {
        return String::new();
    };
    let window = match &usage.period {
        Some(PeriodKind::Weekly) => "7d",
        Some(PeriodKind::Monthly) => "month",
        None => "-",
    };
    let used = format!("{:.0}%", usage.used_percent.unwrap_or(0.0).floor());
    let resets = usage
        .resets_at_ms
        .map_or_else(dash, |at| resets_in(at.saturating_sub(snapshot.now.as_millis())));
    let cells = [
        Cell::left("grok", 7),
        Cell::right(window, 6),
        Cell::right(&used, 7),
        Cell::right("", 2),
        Cell::left(&resets, 10),
    ];
    compose_cells(dim, &cells, Kind::Data, limit)
}

fn grok_product_name_width(usage: &grok::Usage) -> usize {
    usage
        .products
        .iter()
        .map(|product| visible_width(&product.name))
        .fold("product".len(), usize::max)
        .min(24)
        + 2
}

fn compose_grok_product_header(dim: &str, p: &UsageMenuProjection<'_>, limit: usize) -> String {
    let Some(usage) = grok_usage(p) else {
        return String::new();
    };
    let cells = [
        Cell::left("product", grok_product_name_width(usage)),
        Cell::right("used", 7),
    ];
    compose_cells(dim, &cells, Kind::Header, limit)
}

fn compose_grok_product_row(dim: &str, p: &UsageMenuProjection<'_>, index: usize, limit: usize) -> String {
    let Some(usage) = grok_usage(p) else {
        return String::new();
    };
    let Some(product) = usage.products.get(index) else {
        return String::new();
    };
    let name_width = grok_product_name_width(usage);
    let name = safe_text(&product.name, SHORT_TEXT_BYTES);
    let used = codex::format_share(product.used_percent);
    let cells = [
        Cell::left(
            trogonai_harness_text::boundary::prefix_by_bytes(&name, name_width - 2),
            name_width,
        ),
        Cell::right(&used, 7),
    ];
    compose_cells(dim, &cells, Kind::Data, limit)
}

fn grok_plan_width(usage: &grok::Usage) -> usize {
    (visible_width(usage.plan().unwrap_or("-")) + 2).clamp(10, 24)
}

/// `$1,250.00` for an amount in US cents.
fn cents_text(cents: i64) -> String {
    let magnitude = u64::try_from(cents.max(0)).unwrap_or(0);
    format!("${}.{:02}", grouped(magnitude / 100), magnitude % 100)
}

/// `$3.00 of $100.00` when pay-as-you-go has a cap, else `off`. Settings that
/// turn it off win over a leftover cap.
fn grok_payg(usage: &grok::Usage) -> String {
    let cap = usage.on_demand_cap_cents.unwrap_or(0);
    let turned_off = usage
        .settings
        .as_ref()
        .and_then(|settings| settings.on_demand_enabled)
        .is_some_and(|on| !on);
    if cap <= 0 || turned_off {
        return "off".to_owned();
    }
    format!(
        "{} of {}",
        cents_text(usage.on_demand_used_cents.unwrap_or(0)),
        cents_text(cap)
    )
}

/// Header and value share one width, so a narrow terminal drops both.
fn grok_payg_width(usage: &grok::Usage) -> usize {
    visible_width(&grok_payg(usage)).max("pay as you go".len())
}

fn compose_grok_plan_header(dim: &str, p: &UsageMenuProjection<'_>, limit: usize) -> String {
    let Some(usage) = grok_usage(p) else {
        return String::new();
    };
    let cells = [
        Cell::left("plan", grok_plan_width(usage)),
        Cell::right("credits", 11),
        Cell::right("", 3),
        Cell::left("pay as you go", grok_payg_width(usage)),
    ];
    compose_cells(dim, &cells, Kind::Header, limit)
}

fn compose_grok_plan_row(dim: &str, p: &UsageMenuProjection<'_>, limit: usize) -> String {
    let Some(usage) = grok_usage(p) else {
        return String::new();
    };
    let plan_width = grok_plan_width(usage);
    let plan = safe_text(usage.plan().unwrap_or("-"), SHORT_TEXT_BYTES);
    let credits = match usage.prepaid_cents {
        Some(cents) if cents > 0 => cents_text(cents),
        Some(_) => "none".to_owned(),
        None => dash(),
    };
    let payg = grok_payg(usage);
    let cells = [
        Cell::left(
            trogonai_harness_text::boundary::prefix_by_bytes(&plan, plan_width - 1),
            plan_width,
        ),
        Cell::right(&credits, 11),
        Cell::right("", 3),
        Cell::left(&payg, grok_payg_width(usage)),
    ];
    compose_cells(dim, &cells, Kind::Data, limit)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodexSpan {
    Today,
    Days7,
    Month,
    Lifetime,
}

impl CodexSpan {
    const ALL: [Self; 4] = [Self::Today, Self::Days7, Self::Month, Self::Lifetime];

    const fn label(self) -> &'static str {
        match self {
            Self::Today => "today",
            Self::Days7 => "7d",
            Self::Month => "month",
            Self::Lifetime => "lifetime",
        }
    }
}

fn codex_profile<'a>(p: &UsageMenuProjection<'a>) -> Option<&'a codex::Profile> {
    codex_usage(p)?.profile.as_ref()
}

fn model_shares(p: &UsageMenuProjection<'_>) -> Vec<Share> {
    p.snapshot
        .map(|snapshot| snapshot.codex_model_shares(p.period))
        .unwrap_or_default()
}

fn surface_shares(p: &UsageMenuProjection<'_>) -> Vec<Share> {
    p.snapshot
        .map(|snapshot| snapshot.codex_surface_shares(p.period))
        .unwrap_or_default()
}

const fn has_record(profile: &codex::Profile) -> bool {
    profile.peak_day_tokens.is_some()
        || profile.longest_turn_seconds.is_some()
        || profile.streak_days.is_some()
        || profile.best_streak_days.is_some()
        || profile.chats.is_some()
}

const fn has_habits(profile: &codex::Profile) -> bool {
    profile.fast_mode_percent.is_some() || profile.reasoning.is_some()
}

#[derive(Clone, Copy, Debug, Default)]
struct CodexSections {
    /// The model table, shown whenever ChatGPT sent a breakdown.
    model_table: bool,
    /// Rows reserved for the model list. The same in every period, so Tab
    /// never moves the tables below it.
    model_rows: usize,
    surfaces: bool,
    record: bool,
    habits: bool,
}

/// The most models any period lists, and at least the empty message's row.
fn codex_most_models(p: &UsageMenuProjection<'_>) -> usize {
    let Some(snapshot) = p.snapshot else {
        return 1;
    };
    Period::ALL
        .iter()
        .map(|&period| snapshot.codex_model_shares(period).len())
        .fold(1, usize::max)
}

fn codex_rows(p: &UsageMenuProjection<'_>, sections: CodexSections) -> usize {
    let mut rows = 2 + 2;
    if codex_profile(p).is_some() {
        rows += 1 + CodexSpan::ALL.len() + 1;
    }
    if sections.model_table {
        rows += 1 + sections.model_rows + 1;
    }
    for shown in [sections.surfaces, sections.record, sections.habits] {
        if shown {
            rows += 3;
        }
    }
    let windows = codex_window_count(p);
    if windows > 0 {
        rows += 2 + windows;
    }
    rows
}

/// What fits in `visible_rows`, the same in every period. A short terminal
/// loses habits first, then records, then the surface table, then model rows,
/// which then scroll; the plan and its limits stay on screen.
fn codex_sections(p: &UsageMenuProjection<'_>, visible_rows: usize) -> CodexSections {
    let mut sections = CodexSections::default();
    if let Some(snapshot) = p.snapshot
        && snapshot.codex_breakdown().is_some()
    {
        sections.model_table = true;
        sections.model_rows = codex_most_models(p);
        sections.surfaces = !snapshot.codex_surfaces_all().is_empty();
    }
    if let Some(profile) = codex_profile(p) {
        sections.record = has_record(profile);
        sections.habits = has_habits(profile);
    }
    while codex_rows(p, sections) > visible_rows {
        if sections.habits {
            sections.habits = false;
        } else if sections.record {
            sections.record = false;
        } else if sections.surfaces {
            sections.surfaces = false;
        } else if sections.model_rows > 2 {
            sections.model_rows -= 1;
        } else {
            break;
        }
    }
    sections
}

/// The models on screen: all of them when they fit, else a scroll window and
/// one "N more" row in the last reserved row.
#[derive(Clone, Copy, Debug, Default)]
struct ModelWindow {
    start: usize,
    items: usize,
    more: bool,
}

fn codex_model_window(p: &UsageMenuProjection<'_>, visible_rows: usize) -> ModelWindow {
    let count = model_shares(p).len();
    let rows = codex_sections(p, visible_rows).model_rows;
    if count <= rows {
        return ModelWindow {
            items: count,
            ..ModelWindow::default()
        };
    }
    let items = rows.saturating_sub(1).max(1);
    ModelWindow {
        start: p.model_window_start.min(count - items),
        items,
        more: true,
    }
}

fn compose_codex_tokens_row(dim: &str, p: &UsageMenuProjection<'_>, span: CodexSpan, limit: usize) -> String {
    let Some(snapshot) = p.snapshot else {
        return String::new();
    };
    let value = match span {
        CodexSpan::Today => snapshot.codex_tokens(Period::Today),
        CodexSpan::Days7 => snapshot.codex_tokens(Period::Days7),
        CodexSpan::Month => snapshot.codex_tokens(Period::Month),
        CodexSpan::Lifetime => codex_profile(p).and_then(|profile| profile.lifetime_tokens),
    };
    let tokens = value.map_or_else(dash, tenths);
    let cells = [Cell::left(span.label(), 10), Cell::right(&tokens, 10)];
    compose_cells(dim, &cells, Kind::Data, limit)
}

/// As wide as the longest name in any period and the widest header, so Tab
/// never moves the columns.
fn codex_model_name_width(p: &UsageMenuProjection<'_>, limit: usize) -> usize {
    let widest = p.snapshot.map_or(0, |snapshot| {
        snapshot
            .codex_models_all()
            .iter()
            .map(|model| visible_width(&safe_text(&model.name, SHORT_TEXT_BYTES)))
            .max()
            .unwrap_or(0)
    });
    widest
        .max("model (month)".len())
        .min(limit.saturating_sub(MODEL_TAIL_WIDTH))
        .max(8)
}

fn compose_codex_model_header(dim: &str, p: &UsageMenuProjection<'_>, limit: usize) -> String {
    let header = model_header_text(p.period);
    let cells = [
        Cell::left(&header, codex_model_name_width(p, limit)),
        Cell::right("", 2),
        Cell::left("speed", 8),
        Cell::right("share", 7),
    ];
    compose_cells(dim, &cells, Kind::Header, limit)
}

fn compose_codex_model_line(
    dim: &str,
    p: &UsageMenuProjection<'_>,
    slot: usize,
    visible_rows: usize,
    limit: usize,
) -> String {
    let shares = model_shares(p);
    if shares.is_empty() {
        if slot == 0 {
            return compose_text_row(codex_empty_text(p.period), limit, dim, 2);
        }
        return String::new();
    }
    let window = codex_model_window(p, visible_rows);
    if slot < window.items {
        return shares
            .get(window.start + slot)
            .map_or_else(String::new, |share| compose_codex_model_row(dim, p, share, limit));
    }
    if slot == window.items && window.more {
        return compose_codex_model_more(dim, p, &shares, window, limit);
    }
    String::new()
}

fn compose_codex_model_row(dim: &str, p: &UsageMenuProjection<'_>, share: &Share, limit: usize) -> String {
    let name_width = codex_model_name_width(p, limit);
    let mut row = String::new();
    append_name(&mut row, &share.name, name_width);
    let speed = safe_text(&share.speed, SPEED_BYTES);
    let percent = codex::format_share(share.percent);
    let cells = [Cell::right("", 2), Cell::left(&speed, 8), Cell::right(&percent, 7)];
    append_cells(dim, &mut row, &cells, Kind::Data, name_width, limit);
    row
}

/// The models outside the window, summed. The arrow points to where more rows
/// are: down until the window reaches the end, then up.
fn compose_codex_model_more(
    dim: &str,
    p: &UsageMenuProjection<'_>,
    shares: &[Share],
    window: ModelWindow,
    limit: usize,
) -> String {
    let rest: f64 = shares
        .iter()
        .enumerate()
        .filter(|(index, _)| *index < window.start || *index >= window.start + window.items)
        .map(|(_, share)| share.percent)
        .sum();
    let arrow = if window.start + window.items < shares.len() {
        "↓"
    } else {
        "↑"
    };
    let label = format!("{arrow} {} more", shares.len() - window.items);
    let percent = codex::format_share(rest);
    let cells = [
        Cell::left(&label, codex_model_name_width(p, limit)),
        Cell::right("", 2 + 8),
        Cell::right(&percent, 7),
    ];
    compose_cells(dim, &cells, Kind::Data, limit)
}

const fn codex_empty_text(period: Period) -> &'static str {
    match period {
        Period::Today => "no Codex usage reported today",
        Period::Days7 => "no Codex usage reported in the last 7 days",
        Period::Month => "no Codex usage reported this month",
    }
}

/// The surface table on one header row and one data row. The columns are
/// every surface over the breakdown, largest first, in every period; a period
/// without a surface reads `-`. A narrow terminal drops the smallest surfaces.
fn compose_codex_where(dim: &str, p: &UsageMenuProjection<'_>, kind: Kind, limit: usize) -> String {
    let Some(snapshot) = p.snapshot else {
        return String::new();
    };
    let columns = snapshot.codex_surfaces_all();
    let current = surface_shares(p);
    let label = if kind == Kind::Header {
        format!("where ({})", p.period.label())
    } else {
        String::new()
    };
    let names: Vec<String> = columns
        .iter()
        .map(|column| safe_text(&column.name, SHORT_TEXT_BYTES))
        .collect();
    let values: Vec<String> = columns
        .iter()
        .zip(&names)
        .map(|(column, name)| {
            if kind == Kind::Header {
                return name.clone();
            }
            current
                .iter()
                .find(|share| share.name == column.name)
                .map_or_else(dash, |share| codex::format_share(share.percent))
        })
        .collect();
    let mut cells = vec![Cell::left(&label, WHERE_LABEL_WIDTH)];
    cells.extend(
        values
            .iter()
            .zip(&names)
            .map(|(value, name)| Cell::right(value, visible_width(name).max(5) + 3)),
    );
    compose_cells(dim, &cells, kind, limit)
}

/// A column that gives way on narrow terminals: lower ranks stay longer.
#[derive(Clone, Copy, Debug)]
struct Column {
    header: &'static str,
    width: usize,
    left: bool,
    rank: u8,
}

impl Column {
    const fn left(header: &'static str, width: usize, rank: u8) -> Self {
        Self {
            header,
            width,
            left: true,
            rank,
        }
    }

    const fn right(header: &'static str, width: usize, rank: u8) -> Self {
        Self {
            header,
            width,
            left: false,
            rank,
        }
    }
}

/// Which columns fit in `limit`, by rank, keeping their order. Header and data
/// rows share the answer, so their columns always line up.
fn fit_columns(columns: &[Column], limit: usize) -> Vec<bool> {
    let mut keep = vec![false; columns.len()];
    let mut used = 0;
    for rank in 0..MAX_COLUMNS {
        for (index, column) in columns.iter().enumerate() {
            if column.rank == rank && used + column.width <= limit {
                keep[index] = true;
                used += column.width;
            }
        }
    }
    keep
}

/// The header row when `values` is `None`, else a data row.
fn compose_columns(dim: &str, columns: &[Column], values: Option<&[&str]>, limit: usize) -> String {
    let keep = fit_columns(columns, limit);
    let cells: Vec<Cell<'_>> = columns
        .iter()
        .enumerate()
        .filter(|(index, _)| keep[*index])
        .map(|(index, column)| Cell {
            text: values.map_or(column.header, |values| values.get(index).copied().unwrap_or("")),
            width: column.width,
            left: column.left,
        })
        .collect();
    let kind = if values.is_none() { Kind::Header } else { Kind::Data };
    compose_cells(dim, &cells, kind, limit)
}

fn compose_codex_record_row(dim: &str, p: &UsageMenuProjection<'_>, limit: usize) -> String {
    let Some(profile) = codex_profile(p) else {
        return String::new();
    };
    let peak = profile.peak_day_tokens.map_or_else(dash, tenths);
    let longest = turn_length(profile.longest_turn_seconds);
    let streak = day_count(profile.streak_days);
    let best = day_count(profile.best_streak_days);
    let chats = profile.chats.map_or_else(dash, grouped);
    let values = ["", &peak, &longest, &streak, &best, &chats];
    compose_columns(dim, &RECORD_COLUMNS, Some(&values), limit)
}

fn compose_codex_habits_row(dim: &str, p: &UsageMenuProjection<'_>, limit: usize) -> String {
    let Some(profile) = codex_profile(p) else {
        return String::new();
    };
    let fast = whole_percent(profile.fast_mode_percent);
    let reasoning = profile.reasoning.as_deref().map_or_else(dash, |reasoning| {
        let bytes = reasoning.as_bytes();
        let effort = safe_text_within(&bytes[..bytes.len().min(EFFORT_SOURCE_BYTES)], EFFORT_BYTES);
        match profile.reasoning_percent {
            Some(pct) => format!("{effort} {pct:.0}%"),
            None => effort,
        }
    });
    let values = ["", fast.as_str(), reasoning.as_str()];
    compose_columns(dim, &HABITS_COLUMNS, Some(&values), limit)
}

/// `950`, `39.9M`, `401.5M`, `315.7B`: one decimal, as Codex shows tokens.
fn tenths(value: u64) -> String {
    SCALES.iter().find(|(divisor, _)| value >= *divisor).map_or_else(
        || value.to_string(),
        |(divisor, suffix)| format!("{:.1}{suffix}", value as f64 / *divisor as f64),
    )
}

/// `41m`, `30h 41m`.
fn turn_length(seconds: Option<u64>) -> String {
    let Some(seconds) = seconds else {
        return dash();
    };
    let minutes = seconds / 60;
    if minutes < 60 {
        format!("{minutes}m")
    } else {
        format!("{}h {}m", minutes / 60, minutes % 60)
    }
}

/// `132d`.
fn day_count(days: Option<u64>) -> String {
    days.map_or_else(dash, |days| format!("{days}d"))
}

/// `67%`.
fn whole_percent(value: Option<f64>) -> String {
    value.map_or_else(dash, |value| format!("{value:.0}%"))
}

/// `5h`, `7d`, `90m`.
fn window_length(seconds: i64) -> String {
    const DAY: i64 = 24 * 60 * 60;
    const HOUR: i64 = 60 * 60;
    if seconds >= DAY && seconds.rem_euclid(DAY) == 0 {
        format!("{}d", seconds.div_euclid(DAY))
    } else if seconds >= HOUR && seconds.rem_euclid(HOUR) == 0 {
        format!("{}h", seconds.div_euclid(HOUR))
    } else {
        format!("{}m", (seconds + 59).div_euclid(60))
    }
}

/// `in 12m`, `in 2h 13m`, `in 3d 4h`, `now`.
fn resets_in(ms: i64) -> String {
    let minutes = ms.saturating_add(MS_PER_MINUTE - 1).div_euclid(MS_PER_MINUTE);
    if minutes <= 0 {
        "now".to_owned()
    } else if minutes < 60 {
        format!("in {minutes}m")
    } else if minutes < MINUTES_PER_DAY {
        format!("in {}h {}m", minutes / 60, minutes % 60)
    } else {
        format!(
            "in {}d {}h",
            minutes / MINUTES_PER_DAY,
            (minutes % MINUTES_PER_DAY) / 60
        )
    }
}

fn share_of(part: f64, whole: f64) -> Option<f64> {
    (whole > 0.0).then(|| part / whole * 100.0)
}

fn optional_percent(value: Option<f64>) -> String {
    value.map_or_else(dash, |value| format!("{value:.1}%"))
}

/// `850ms`, `2.1s`.
fn duration(ms: Option<f64>) -> String {
    match ms {
        None => dash(),
        Some(ms) if ms < 1000.0 => format!("{ms:.0}ms"),
        Some(ms) => format!("{:.1}s", ms / 1000.0),
    }
}

/// `$1,234.56`, or four decimals below one dollar.
fn money(value: f64) -> String {
    if value < 1.0 {
        return format!("${value:.4}");
    }
    let cents = (value * 100.0).round() as u64;
    format!("${}.{:02}", grouped(cents / 100), cents % 100)
}

/// `3,665`.
fn grouped(value: u64) -> String {
    let raw = value.to_string();
    let mut out = String::with_capacity(raw.len() + raw.len() / 3);
    for (index, digit) in raw.chars().enumerate() {
        if index > 0 && (raw.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `950`, `12K`, `6.9M`, `1.2B`.
fn compact(value: u64) -> String {
    SCALES.iter().find(|(divisor, _)| value >= *divisor).map_or_else(
        || value.to_string(),
        |(divisor, suffix)| {
            let scaled = value as f64 / *divisor as f64;
            if scaled < 10.0 {
                format!("{scaled:.1}{suffix}")
            } else {
                format!("{scaled:.0}{suffix}")
            }
        },
    )
}

#[cfg(test)]
mod tests;
