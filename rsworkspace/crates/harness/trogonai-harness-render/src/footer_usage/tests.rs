use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_text::width::visible_width_ignoring_ansi;
use trogonai_harness_types::UnixMillis;
use trogonai_harness_usage::cache::{Entry, Finished, Stamped, Today};
use trogonai_harness_usage::codex::{
    Breakdown, BreakdownDay, Credits, Day, Limit, ModelValue, Profile, SurfaceValue, Window,
};
use trogonai_harness_usage::dashboard::Snapshot;
use trogonai_harness_usage::grok::{Product, Settings};
use trogonai_harness_usage::report::{Budget, RefreshPeriod};
use trogonai_harness_usage::view::Views;

use super::*;

mod constants;
use constants::{MS_PER_DAY, MS_PER_HOUR, MS_PER_SECOND, TEST_NOW, TEST_WIDTHS};

fn fetched_at() -> UnixMillis {
    UnixMillis::new(TEST_NOW.as_millis() - 2 * MS_PER_MINUTE)
}

fn after_now(ms: i64) -> i64 {
    TEST_NOW.as_millis() + ms
}

fn test_row(model: &str, cost: f64, requests: u64, tokens: u64) -> ModelRow {
    let weight = requests as f64;
    ModelRow {
        model: model.to_owned(),
        totals: Totals {
            request_count: requests,
            input_tokens: tokens / 100,
            output_tokens: tokens / 50,
            reasoning_tokens: tokens / 60,
            cache_read_tokens: tokens - tokens / 100 - tokens / 50 - tokens / 20,
            cache_write_tokens: tokens / 20,
            total_cost: cost,
            cache_hit_requests: weight * 0.954,
            failed_requests: weight * 0.004,
            ttft_weighted: 2100.0 * weight,
            ttft_requests: requests,
            tps_weighted: 58.0 * weight,
            tps_requests: requests,
        },
    }
}

fn month_models() -> Vec<ModelRow> {
    vec![
        test_row("anthropic/claude-opus-5.5", 6551.12, 43312, 14_500_000_000),
        test_row("openai/gpt-5.6-luna", 14.10, 5396, 41_000_000),
        test_row("openai/gpt-6.1-sol", 11.02, 640, 29_000_000),
        test_row("google/gemini-3.1-flash-lite-image-preview", 9.80, 212, 3_900_000),
        test_row("anthropic/claude-haiku-4.5", 6.12, 363, 9_100_000),
    ]
}

fn test_budget() -> Budget {
    Budget {
        limit: 31600.0,
        spent: 6596.55,
        period: RefreshPeriod::Monthly,
    }
}

/// Today lists the first three models, 7d the first four, and the month
/// all of them, every view current.
fn test_entry(today: &[ModelRow], days_7: &[ModelRow], month: &[ModelRow], budget: bool) -> Entry {
    let day = UtcDay::of(TEST_NOW);
    Entry {
        today: Some(Today {
            day,
            at_ms: fetched_at(),
            models: today.to_vec(),
        }),
        finished: Some(Finished {
            day,
            at_ms: fetched_at(),
            days_7: days_7.to_vec(),
            month: month.to_vec(),
        }),
        budget: budget.then(|| Stamped {
            at_ms: fetched_at(),
            value: test_budget(),
        }),
        codex: None,
        grok: None,
    }
}

fn snapshot_of(status: Status, views: Views) -> Snapshot {
    Snapshot {
        views,
        status,
        label: "acme-design-tools-platform (trogonai-agent login)".to_owned(),
        now: TEST_NOW,
        scope: Some(Scope::Member),
        codex: None,
        grok: None,
        local_since: None,
        plan_limits: None,
        plan_failure: None,
    }
}

fn test_snapshot(status: Status, budget: bool, month: &[ModelRow]) -> Snapshot {
    let today = month.len().min(3);
    let days_7 = month.len().min(4);
    let entry = test_entry(&month[..today], &month[today..days_7], &month[today..], budget);
    snapshot_of(status, Views::build(Some(&entry), TEST_NOW))
}

fn projection(snapshot: &Snapshot) -> UsageMenuProjection<'_> {
    UsageMenuProjection {
        active: true,
        snapshot: Some(snapshot),
        ..UsageMenuProjection::default()
    }
}

/// Every row's trimmed text, read back from a VT grid.
struct Screen {
    lines: Vec<String>,
}

impl Screen {
    fn count(&self) -> usize {
        self.lines.len()
    }

    fn row(&self, index: usize) -> &str {
        &self.lines[index]
    }

    fn find(&self, needle: &str) -> Option<usize> {
        self.lines.iter().position(|line| line.contains(needle))
    }

    fn widest(&self) -> usize {
        self.widest_from(0)
    }

    fn widest_from(&self, first: usize) -> usize {
        self.lines[first..]
            .iter()
            .map(|line| visible_width(line))
            .max()
            .unwrap_or(0)
    }
}

fn draw(p: &UsageMenuProjection<'_>, width: u16, visible_rows: u16) -> Screen {
    let theme = RenderTheme::default();
    let rows =
        u16::try_from(desired_row_count(p).min(usize::from(visible_rows))).expect("the row count fits a terminal");
    let mut grid = Grid::new(width, rows).expect("a valid grid");
    for index in 0..rows {
        let row = compose_row(&theme, p, index, rows, width);
        assert!(
            visible_width_ignoring_ansi(&row) <= usize::from(width),
            "row {index} passes {width} columns: {row:?}"
        );
        grid.feed(format!("\x1b[{};1H", index + 1).as_bytes())
            .expect("valid cursor movement");
        grid.feed(row.as_bytes()).expect("valid terminal output");
    }
    let lines = (1..=rows)
        .map(|row| {
            let mut text = String::new();
            grid.row_text_trimmed(row, &mut text);
            text
        })
        .collect();
    Screen { lines }
}

fn end_column(line: &str, needle: &str) -> Option<usize> {
    let at = line.find(needle)?;
    Some(visible_width(&line[..at + needle.len()]))
}

fn start_column(line: &str, needle: &str) -> Option<usize> {
    let at = line.find(needle)?;
    Some(visible_width(&line[..at]))
}

fn last_end_column(line: &str, needle: &str) -> Option<usize> {
    let at = line.rfind(needle)?;
    Some(visible_width(&line[..at + needle.len()]))
}

fn column(line: &str, found: Option<usize>, needle: &str) -> usize {
    found.unwrap_or_else(|| panic!("{needle:?} is not in {line:?}"))
}

fn ends(line: &str, needle: &str) -> usize {
    column(line, end_column(line, needle), needle)
}

fn starts(line: &str, needle: &str) -> usize {
    column(line, start_column(line, needle), needle)
}

fn found(screen: &Screen, needle: &str) -> usize {
    screen
        .find(needle)
        .unwrap_or_else(|| panic!("{needle:?} is not on screen: {:#?}", screen.lines))
}

#[test]
fn the_df_view_lines_its_numbers_up_under_the_headers_at_every_width() {
    let snapshot = test_snapshot(Status::Ready, true, &month_models());
    let p = projection(&snapshot);
    for width in TEST_WIDTHS {
        let screen = draw(&p, width, 40);
        assert!(screen.row(0).starts_with("usage: acme-de"));
        assert!(screen.row(0).ends_with("updated 2m ago"));
        assert_eq!(usize::from(width), visible_width(screen.row(0)));
        assert_eq!(
            usize::from(width) >= "usage: acme-design-tools-platform (trogonai-agent login)  updated 2m ago".len(),
            screen
                .row(0)
                .contains("acme-design-tools-platform (trogonai-agent login)")
        );

        assert_eq!("period        spent  requests  tokens", screen.row(2));
        let spent_end = ends(screen.row(2), "spent");
        assert_eq!(spent_end, ends(screen.row(3), "$6,576.24"));
        assert_eq!(spent_end, ends(screen.row(5), "$6,592.16"));
        assert_eq!(ends(screen.row(2), "requests"), ends(screen.row(5), "49,923"));
        assert!(screen.row(4).starts_with("7d "));

        let budget = found(&screen, "budget");
        assert_eq!(ends(screen.row(budget), "use%"), ends(screen.row(budget + 1), "21%"));
        assert_eq!(width >= 55, screen.row(budget + 1).contains("nov 1"));
        assert_eq!(width >= 47, screen.row(budget).contains("size"));

        let header = found(&screen, "model (month)");
        assert!(screen.row(header + 1).starts_with("❯ anthropi"));
        assert!(screen.row(header + 2).starts_with("  openai/g"));
        assert_eq!(
            usize::from(width) >= GUTTER + 42 + ModelColumns::Small.width(),
            screen.find("google/gemini-3.1-flash-lite-image-preview").is_some()
        );
        let model_spent = ends(screen.row(header), "spent");
        assert_eq!(model_spent, ends(screen.row(header + 1), "$6,551.12"));
        assert_eq!(model_spent, ends(screen.row(header + 2), "$14.10"));
    }
}

#[test]
fn a_local_record_shows_requests_and_tokens_without_spend() {
    let mut month = month_models();
    for row in &mut month {
        row.totals.total_cost = 0.0;
    }
    let mut snapshot = test_snapshot(Status::Ready, false, &month);
    snapshot.scope = Some(Scope::Local);
    snapshot.label = trogonai_harness_usage::local::LocalSignIn::of(
        trogonai_harness_types::config::CredentialSource::Configured,
        trogonai_harness_types::ProviderId::Gateway,
    )
    .expect("a provider without usage reports")
    .label()
    .to_owned();
    let p = projection(&snapshot);
    assert!(is_local(&p) && shows_tables(&p) && !is_plan(&p));

    let screen = draw(&p, 120, 40);
    assert!(screen.row(0).contains("recorded locally by trogonai"));
    assert!(screen.row(0).ends_with("recorded on this machine"));
    assert!(screen.find("$").is_none());
    assert_eq!(ends(screen.row(2), "spent"), ends(screen.row(3), "-"));
    assert_eq!(ends(screen.row(2), "requests"), ends(screen.row(5), "49,923"));

    snapshot.status = Status::Failed(Failure::Ledger);
    let failed = draw(&projection(&snapshot), 120, 40);
    assert!(failed.row(0).contains("couldn't read trogonai's local record"));
}

#[test]
fn a_plans_limits_draw_above_the_local_record() {
    let mut snapshot = test_snapshot(Status::Ready, false, &month_models());
    snapshot.scope = Some(Scope::Local);
    let window = |used: f64, seconds: i64| codex::Window {
        used_percent: used,
        window_seconds: seconds,
        resets_at_ms: Some(snapshot.now.as_millis() + 2 * 3_600_000),
    };
    snapshot.plan_limits = Some(Stamped {
        at_ms: snapshot.now,
        value: vec![
            codex::Limit {
                name: "5h".to_owned(),
                reached: false,
                primary: Some(window(30.0, 5 * 3600)),
                secondary: None,
            },
            codex::Limit {
                name: "weekly".to_owned(),
                reached: true,
                primary: Some(window(100.0, 7 * 24 * 3600)),
                secondary: None,
            },
        ],
    });
    let p = projection(&snapshot);

    let screen = draw(&p, 120, 40);
    assert!(screen.row(2).starts_with("limit"), "{:?}", screen.lines);
    assert!(screen.row(3).starts_with("5h"), "{:?}", screen.lines);
    assert!(screen.row(3).contains("30%"), "{:?}", screen.lines);
    assert!(screen.row(4).starts_with("weekly"), "{:?}", screen.lines);
    assert!(screen.row(4).contains("100%"), "{:?}", screen.lines);
    // The local record follows, one blank row below.
    assert!(screen.row(6).contains("requests"), "{:?}", screen.lines);
    assert_eq!(
        desired_row_count(&p),
        desired_row_count(&projection(&{
            let mut plain = snapshot.clone();
            plain.plan_limits = None;
            plain
        })) + 4
    );
}

#[test]
fn the_df_view_stays_content_sized_on_wide_terminals_and_drops_columns_on_narrow_ones() {
    let snapshot = test_snapshot(Status::Ready, true, &month_models());
    let p = projection(&snapshot);

    let content_width = GUTTER + 42 + ModelColumns::Full.width();
    let at_100 = draw(&p, 100, 40);
    let at_240 = draw(&p, 240, 40);
    assert_eq!(content_width, at_100.widest_from(1));
    assert_eq!(content_width, at_240.widest_from(1));
    for index in 1..at_100.count() {
        assert_eq!(at_100.row(index), at_240.row(index));
    }
    assert!(at_240.row(0).ends_with("updated 2m ago"));
    assert_eq!(240, visible_width(at_240.row(0)));

    let at_80 = draw(&p, 80, 40);
    let h80 = at_80.row(found(&at_80, "model (month)"));
    assert!(!h80.contains("share") && h80.contains("tokens"));
    assert!(at_80.find("google/gemini-3.1-flash-lite-image-preview").is_some());
    let at_72 = draw(&p, 72, 40);
    let h72 = at_72.row(found(&at_72, "model (month)"));
    assert!(!h72.contains("tokens") && h72.contains("requests"));
    assert!(at_72.find("google/gemini-3.1-flash-lite-image-preview").is_some());
    let at_40 = draw(&p, 40, 40);
    assert!(at_40.find("google/gemini-3.1-flash-lite-image-preview").is_none());
    assert!(at_40.find("google").is_some());
    assert!(at_40.widest() <= 40);
}

#[test]
fn the_detail_screen_shows_one_model_across_today_7d_and_month() {
    let snapshot = test_snapshot(Status::Ready, true, &month_models());
    let p = UsageMenuProjection {
        detail: true,
        selected_model: 3,
        ..projection(&snapshot)
    };
    for width in TEST_WIDTHS {
        let screen = draw(&p, width, 40);
        assert_eq!(DETAIL_ROWS, screen.count());
        assert!(screen.row(0).contains("model 4 of 5") || width < 80);
        assert!(screen.row(0).ends_with("updated 2m ago"));
        if usize::from(width) >= cells_width(&DETAIL_PERIOD_HEADER) {
            assert_eq!("period        spent   share  requests  tokens", screen.row(2));
        } else {
            assert!(screen.row(2).starts_with("period        spent   share  requests"));
        }
        assert!(screen.row(3).starts_with("today"));
        assert_eq!(ends(screen.row(2), "spent"), ends(screen.row(3), "-"));
        assert_eq!(ends(screen.row(2), "spent"), ends(screen.row(5), "$9.80"));

        let tokens = found(&screen, "tokens ");
        let wide = width >= 62;
        assert_eq!(wide, screen.row(tokens).contains("cache write"));
        assert_eq!(
            !wide && usize::from(width) >= cells_width(&TOKENS_HEADER_NARROW),
            screen.row(tokens).contains("cache wr") && !screen.row(tokens).contains("cache write")
        );
        let perf = found(&screen, "perf");
        assert_eq!(ends(screen.row(perf), "cache hit"), ends(screen.row(perf + 3), "95.4%"));
        assert!(screen.row(perf + 3).contains("2.1s"));
        assert!(screen.row(perf + 3).contains("0.4%"));
        assert!(screen.widest() <= usize::from(width));
    }
}

#[test]
fn the_model_list_scrolls_and_sums_what_is_below_the_window() {
    let many: Vec<ModelRow> = (0..25_u32)
        .map(|index| test_row(&format!("provider/m{index:02}"), f64::from(100 - index), 10, 1000))
        .collect();
    let snapshot = test_snapshot(Status::Ready, false, &many);
    let p = projection(&snapshot);
    assert_eq!(table_rows(&p) + MAX_MODEL_ROWS + 1, desired_row_count(&p));
    let screen = draw(&p, 80, 40);
    assert!(screen.find("provider/m09").is_some());
    assert!(screen.find("provider/m10").is_none());
    let more = screen.row(found(&screen, "15 more"));
    assert!(more.contains("$1,245.00"));

    let short_rows = u16::try_from(table_rows(&p) + 4).expect("a small row count");
    let short = draw(&p, 80, short_rows);
    assert!(short.find("provider/m02").is_some() && short.find("provider/m03").is_none());
    assert!(short.find("22 more").is_some());
}

#[test]
fn states_without_numbers_say_so_in_one_line() {
    let unavailable = test_snapshot(Status::Unavailable(Unavailable::NoGatewaySignIn), false, &[]);
    let screen = draw(&projection(&unavailable), 80, 40);
    assert_eq!("usage: not signed in to AI Gateway", screen.row(0));
    assert_eq!("  (use /login, or set AI_GATEWAY_API_KEY)", screen.row(2));

    let other = test_snapshot(Status::Unavailable(Unavailable::UnsupportedProvider), false, &[]);
    let other_screen = draw(&projection(&other), 80, 40);
    assert_eq!("usage: this provider's usage isn't shown yet", other_screen.row(0));
    assert_eq!(
        "  (use /provider and pick AI Gateway to see AI Gateway usage)",
        other_screen.row(2)
    );

    let fetching = snapshot_of(Status::Fetching, Views::build(None, TEST_NOW));
    let first = draw(&projection(&fetching), 80, 40);
    assert!(
        first
            .row(0)
            .starts_with("usage: acme-design-tools-platform (trogonai-agent login)  ")
    );
    assert!(first.row(0).ends_with("fetching…"));
    assert_eq!(80, visible_width(first.row(0)));

    let month = month_models();
    let entry = test_entry(&[], &month[..4], &month, false);
    let empty_today = snapshot_of(Status::Ready, Views::build(Some(&entry), TEST_NOW));
    let today = draw(
        &UsageMenuProjection {
            period: Period::Today,
            ..projection(&empty_today)
        },
        80,
        40,
    );
    assert!(today.find("no usage today (UTC)").is_some());
    assert!(today.row(3).starts_with("today       $0.0000"));
}

#[test]
fn the_current_model_is_bold_and_colorless_in_every_theme() {
    let snapshot = test_snapshot(Status::Ready, false, &month_models());
    let p = projection(&snapshot);
    let first_model = u16::try_from(table_rows(&p)).expect("a small row index");
    for theme in [RenderTheme::new(false, None), RenderTheme::new(true, None)] {
        let row = compose_row(&theme, &p, first_model, 40, 120);
        assert!(row.starts_with(&format!("{BOLD_STYLE}❯ ")));
        assert!(!row.contains("[3"));
        assert!(!row.contains("[4"));
        assert!(!row.contains(";3"));
    }
}

#[test]
fn network_text_cannot_inject_terminal_controls() {
    let evil = [test_row("evil/\x1b[2Jmodel", 1.0, 1, 1)];
    let snapshot = test_snapshot(Status::Ready, false, &evil);
    let p = projection(&snapshot);
    let first_model = u16::try_from(table_rows(&p)).expect("a small row index");
    let row = compose_row(&RenderTheme::default(), &p, first_model, 40, 80);
    assert!(!row.contains("\x1b[2J"));
    assert!(row.contains("evil/?[2Jmodel"));
}

#[test]
fn network_text_cannot_reorder_or_hide_characters_on_the_terminal() {
    for name in ["evil/\u{9b}31mred", "evil/\u{202e}edoc", "evil/\u{200b}hidden"] {
        let rows = [test_row(name, 1.0, 1, 1)];
        let snapshot = test_snapshot(Status::Ready, false, &rows);
        let p = projection(&snapshot);
        let first_model = u16::try_from(table_rows(&p)).expect("a small row index");
        let row = compose_row(&RenderTheme::default(), &p, first_model, 40, 80);
        for raw in ["\u{9b}", "\u{202e}", "\u{200b}"] {
            assert!(!row.contains(raw), "{raw:?} reached the terminal in {row:?}");
        }
        assert!(row.contains("evil/?"));
    }
    assert_eq!("evil/??bad", safe_text_within(b"evil/\xff\xfebad", NAME_BYTES));
}

#[test]
fn safe_text_cuts_only_between_characters() {
    assert_eq!("ab", safe_text("ab\u{e9}", 3));
    assert_eq!("ab\u{e9}", safe_text("ab\u{e9}", 4));
    assert_eq!("a?b", safe_text("a\u{202e}b", 4));
}

#[test]
fn relative_times() {
    assert_eq!("just now", ago_text(59 * MS_PER_SECOND));
    assert_eq!("2m ago", ago_text(2 * MS_PER_MINUTE));
    assert_eq!("3h ago", ago_text(3 * MS_PER_HOUR + 5));
    assert_eq!("2d ago", ago_text(2 * MS_PER_DAY));
    assert_eq!("just now", ago_text(-5));
}

fn codex_snapshot(status: Status, value: Option<codex::Usage>) -> Snapshot {
    Snapshot {
        label: "codex (ChatGPT)".to_owned(),
        scope: Some(Scope::Codex),
        codex: value.map(|value| Stamped {
            at_ms: fetched_at(),
            value,
        }),
        ..test_snapshot(status, false, &[])
    }
}

fn codex_usage_of(plan: &str) -> codex::Usage {
    codex::Usage {
        plan: plan.to_owned(),
        limits: Vec::new(),
        credits: None,
        spend_limit_reached: false,
        profile: None,
        breakdown: None,
    }
}

fn unlimited_credits() -> Option<Credits> {
    Some(Credits {
        has_credits: true,
        unlimited: true,
        balance: None,
    })
}

#[test]
fn a_codex_plan_without_activity_or_limit_windows_shows_only_the_plan() {
    let business = codex::Usage {
        credits: unlimited_credits(),
        ..codex_usage_of("business")
    };
    let snapshot = codex_snapshot(Status::Ready, Some(business));
    let p = projection(&snapshot);
    assert!(shows_tables(&p) && is_codex(&p));
    for width in TEST_WIDTHS {
        let screen = draw(&p, width, 40);
        assert_eq!(4, screen.count());
        assert!(screen.row(0).starts_with("usage: codex (ChatGPT)"));
        assert!(screen.row(0).ends_with("updated 2m ago"));
        assert_eq!("plan          credits   spend limit", screen.row(2));
        assert_eq!("business    unlimited   not reached", screen.row(3));
        assert!(screen.widest() <= usize::from(width));
    }
}

fn window(used_percent: f64, window_seconds: i64, resets_at_ms: i64) -> Option<Window> {
    Some(Window {
        used_percent,
        window_seconds,
        resets_at_ms: Some(resets_at_ms),
    })
}

#[test]
fn a_codex_plans_windows_line_up_under_their_headers_at_every_width() {
    let plus = codex::Usage {
        limits: vec![
            Limit {
                name: "codex".to_owned(),
                reached: false,
                primary: window(42.0, 5 * 3600, after_now((2 * 60 + 13) * MS_PER_MINUTE)),
                secondary: window(18.0, 7 * 86400, after_now((3 * 24 + 4) * MS_PER_HOUR)),
            },
            Limit {
                name: "code review".to_owned(),
                reached: true,
                primary: window(100.0, 7 * 86400, after_now(-5)),
                secondary: None,
            },
        ],
        credits: Some(Credits {
            has_credits: false,
            unlimited: false,
            balance: None,
        }),
        spend_limit_reached: true,
        ..codex_usage_of("plus")
    };
    let snapshot = codex_snapshot(Status::Ready, Some(plus));
    let p = projection(&snapshot);
    for width in TEST_WIDTHS {
        let screen = draw(&p, width, 40);
        assert_eq!(9, screen.count());
        assert_eq!("plus             none       reached", screen.row(3));
        let header = screen.row(5);
        assert_eq!("limit        window   used  resets", header);
        assert_eq!("codex            5h    42%  in 2h 13m", screen.row(6));
        assert_eq!("codex            7d    18%  in 3d 4h", screen.row(7));
        assert_eq!("code review      7d   100%  now", screen.row(8));
        let window_end = ends(header, "window");
        assert_eq!(window_end, ends(screen.row(6), " 5h"));
        assert_eq!(window_end, ends(screen.row(7), " 7d"));
        assert_eq!(window_end, ends(screen.row(8), " 7d"));
        assert_eq!(ends(header, "used"), ends(screen.row(6), "42%"));
        assert!(screen.widest() <= usize::from(width));
    }
}

fn test_profile() -> Profile {
    Profile {
        name: Some("samdoe".to_owned()),
        as_of_day: Some(UtcDay::new(20737)),
        lifetime_tokens: Some(315_686_778_511),
        peak_day_tokens: Some(11_594_630_891),
        longest_turn_seconds: Some(110_473),
        streak_days: Some(132),
        best_streak_days: Some(132),
        chats: Some(11_374),
        fast_mode_percent: Some(66.54),
        reasoning: Some("xhigh".to_owned()),
        reasoning_percent: Some(85.06),
        days: vec![
            Day {
                day: UtcDay::new(20736),
                tokens: 52_293_426,
            },
            Day {
                day: UtcDay::new(20737),
                tokens: 39_877_412,
            },
        ],
    }
}

fn model_value(model: &str, speed: &str, value: f64) -> ModelValue {
    ModelValue {
        model: model.to_owned(),
        speed: speed.to_owned(),
        value,
    }
}

fn surface_value(surface: &str, value: f64) -> SurfaceValue {
    SurfaceValue {
        surface: surface.to_owned(),
        value,
    }
}

/// Yesterday: nine model and speed pairs, so the month lists six and sums
/// three; today: two models and a sliver.
fn test_breakdown() -> Breakdown {
    Breakdown {
        days: vec![
            BreakdownDay {
                day: UtcDay::new(20736),
                models: vec![
                    model_value("gpt-6-astra", "fast", 20.0),
                    model_value("gpt-6.1-sol", "standard", 1.0),
                    model_value("gpt-5.6-luna", "standard", 1.0),
                    model_value("gpt-5.6-sol", "standard", 1.0),
                    model_value("gpt-6-sol", "standard", 1.0),
                    model_value("gpt-6-astra", "standard", 1.0),
                    model_value("gpt-5.6-luna", "fast", 1.0),
                ],
                surfaces: vec![surface_value("cli", 26.0)],
            },
            BreakdownDay {
                day: UtcDay::new(20737),
                models: vec![
                    model_value("gpt-6.1-sol", "fast", 10.0),
                    model_value("gpt-6.1-sol", "standard", 7.0),
                    model_value("gpt-6-luna", "standard", 0.005),
                ],
                surfaces: vec![surface_value("desktop_app", 10.0), surface_value("cli", 7.005)],
            },
        ],
    }
}

fn test_business() -> codex::Usage {
    codex::Usage {
        credits: unlimited_credits(),
        profile: Some(test_profile()),
        breakdown: Some(test_breakdown()),
        ..codex_usage_of("business")
    }
}

#[test]
fn the_codex_view_lines_up_under_its_headers_at_every_width() {
    let snapshot = codex_snapshot(Status::Ready, Some(test_business()));
    let p = projection(&snapshot);
    assert!(codex_has_periods(&p));
    for width in TEST_WIDTHS {
        let screen = draw(&p, width, 40);
        assert_eq!(30, screen.count());
        let full_heading = "usage: codex (ChatGPT), samdoe";
        let expected_heading = if usize::from(width) >= full_heading.len() + 2 + "updated 2m ago".len() {
            full_heading
        } else {
            "usage: codex"
        };
        assert!(screen.row(0).starts_with(expected_heading));
        assert!(screen.row(0).ends_with("updated 2m ago"));
        assert_eq!("period        tokens", screen.row(2));
        assert_eq!("today          39.9M", screen.row(3));
        assert_eq!("lifetime      315.7B", screen.row(6));

        let models = screen.row(8);
        assert!(models.starts_with("model (month)"));
        let expected = [
            ("gpt-6-astra", "fast", "46.5%"),
            ("gpt-6.1-sol", "fast", "23.3%"),
            ("gpt-6.1-sol", "standard", "18.6%"),
            ("gpt-5.6-luna", "fast", "2.3%"),
            ("gpt-5.6-luna", "standard", "2.3%"),
            ("gpt-5.6-sol", "standard", "2.3%"),
            ("gpt-6-astra", "standard", "2.3%"),
            ("gpt-6-sol", "standard", "2.3%"),
            ("gpt-6-luna", "standard", "<0.1%"),
        ];
        for (offset, (name, speed, share)) in expected.into_iter().enumerate() {
            let row = screen.row(9 + offset);
            assert!(row.starts_with(name), "{row:?} does not start with {name:?}");
            assert_eq!(starts(models, "speed"), starts(row, speed));
            assert_eq!(ends(models, "share"), ends(row, share));
        }
        assert!(screen.find("more").is_none());

        let surfaces = screen.row(19);
        assert!(surfaces.starts_with("where (month)"));
        assert_eq!(ends(surfaces, "cli"), ends(screen.row(20), "76.7%"));
        assert_eq!(ends(surfaces, "desktop app"), ends(screen.row(20), "23.3%"));

        let record = screen.row(22);
        assert!(record.starts_with("record"));
        assert_eq!(ends(record, "peak day"), ends(screen.row(23), "11.6B"));
        assert_eq!(ends(record, "streak"), ends(screen.row(23), "132d"));
        if width >= 71 {
            assert_eq!(ends(record, "longest chat"), ends(screen.row(23), "30h 41m"));
            assert_eq!(
                ends(record, "best streak"),
                column(screen.row(23), last_end_column(screen.row(23), "132d"), "132d")
            );
            assert_eq!(ends(record, "chats"), ends(screen.row(23), "11,374"));
        } else {
            assert!(!record.contains("best streak"));
        }

        let habits = screen.row(25);
        assert_eq!(ends(habits, "fast mode"), ends(screen.row(26), "67%"));
        assert_eq!(ends(habits, "reasoning"), ends(screen.row(26), "xhigh 85%"));
        assert!(!habits.contains("skill"));
        assert!(screen.find("top (all time)").is_none());

        assert_eq!("plan          credits   spend limit", screen.row(28));
        assert_eq!("business    unlimited   not reached", screen.row(29));
        assert!(screen.widest() <= usize::from(width));
    }
}

#[test]
fn tab_changes_the_codex_model_and_surface_numbers_without_moving_any_row_or_column() {
    let snapshot = codex_snapshot(Status::Ready, Some(test_business()));
    let month = draw(&projection(&snapshot), 80, 40);
    for period in [Period::Today, Period::Days7] {
        let screen = draw(
            &UsageMenuProjection {
                period,
                ..projection(&snapshot)
            },
            80,
            40,
        );
        assert_eq!(month.count(), screen.count());
        for table in ["where (", "record", "habits", "plan"] {
            assert_eq!(found(&month, table), found(&screen, table));
        }
        assert_eq!(starts(month.row(8), "speed"), starts(screen.row(8), "speed"));
        assert_eq!(ends(month.row(19), "desktop app"), ends(screen.row(19), "desktop app"));
        assert_eq!("today          39.9M", screen.row(3));
    }

    let today = draw(
        &UsageMenuProjection {
            period: Period::Today,
            ..projection(&snapshot)
        },
        80,
        40,
    );
    let models = today.row(8);
    assert!(models.starts_with("model (today)"));
    assert!(today.row(9).starts_with("gpt-6.1-sol"));
    assert_eq!(ends(models, "share"), ends(today.row(9), "58.8%"));
    assert_eq!(ends(models, "share"), ends(today.row(10), "41.2%"));
    assert!(today.row(11).starts_with("gpt-6-luna"));
    assert_eq!(ends(models, "share"), ends(today.row(11), "<0.1%"));
    for index in 12..18 {
        assert_eq!("", today.row(index));
    }
    let surfaces = today.row(19);
    assert!(surfaces.starts_with("where (today)"));
    assert!(starts(surfaces, "cli") < starts(surfaces, "desktop app"));
    assert_eq!(ends(surfaces, "cli"), ends(today.row(20), "41.2%"));
    assert_eq!(ends(surfaces, "desktop app"), ends(today.row(20), "58.8%"));
}

#[test]
fn a_codex_period_without_usage_says_so_and_keeps_its_rows() {
    let mut breakdown = test_breakdown();
    breakdown.days.truncate(1);
    let yesterday_only = codex::Usage {
        profile: Some(test_profile()),
        breakdown: Some(breakdown),
        ..codex_usage_of("business")
    };
    let snapshot = codex_snapshot(Status::Ready, Some(yesterday_only));
    let month = draw(&projection(&snapshot), 80, 40);
    let screen = draw(
        &UsageMenuProjection {
            period: Period::Today,
            ..projection(&snapshot)
        },
        80,
        40,
    );
    assert_eq!(month.count(), screen.count());
    assert!(screen.row(8).starts_with("model (today)"));
    assert_eq!("  no Codex usage reported today", screen.row(9));
    for index in 10..16 {
        assert_eq!("", screen.row(index));
    }
    let surfaces = found(&screen, "where (");
    assert_eq!(found(&month, "where ("), surfaces);
    assert_eq!(ends(screen.row(surfaces), "cli"), ends(screen.row(surfaces + 1), "-"));
}

#[test]
fn a_short_codex_terminal_drops_habits_records_surfaces_then_scrolls_the_models_never_the_plan() {
    let snapshot = codex_snapshot(Status::Ready, Some(test_business()));
    let p = projection(&snapshot);
    assert_eq!(30, desired_row_count(&p));
    let plan_row = "business    unlimited   not reached";

    let no_habits = draw(&p, 80, 27);
    assert!(no_habits.find("habits").is_none() && no_habits.find("record").is_some());
    assert_eq!(plan_row, no_habits.row(26));

    let no_record = draw(&p, 80, 24);
    assert!(no_record.find("record").is_none() && no_record.find("where (").is_some());
    assert_eq!(plan_row, no_record.row(23));

    let no_surfaces = draw(&p, 80, 21);
    assert!(no_surfaces.find("where (").is_none() && no_surfaces.find("more").is_none());
    assert_eq!(plan_row, no_surfaces.row(20));

    let scrolls = draw(&p, 80, 15);
    assert_eq!(2, visible_model_items(&p, 15));
    assert!(scrolls.row(9).starts_with("gpt-6-astra"));
    assert!(scrolls.row(10).starts_with("gpt-6.1-sol"));
    assert!(scrolls.row(11).starts_with("↓ 7 more"));
    assert_eq!(plan_row, scrolls.row(14));

    let bottom = draw(
        &UsageMenuProjection {
            model_window_start: 40,
            ..projection(&snapshot)
        },
        80,
        15,
    );
    assert!(bottom.row(9).starts_with("gpt-6-sol"));
    assert!(bottom.row(10).starts_with("gpt-6-luna"));
    assert!(bottom.row(11).starts_with("↑ 7 more"));

    let today = draw(
        &UsageMenuProjection {
            period: Period::Today,
            ..projection(&snapshot)
        },
        80,
        15,
    );
    assert!(today.find("more").is_none());
    assert_eq!(plan_row, today.row(14));
}

fn grok_snapshot(status: Status, value: Option<grok::Usage>) -> Snapshot {
    Snapshot {
        label: "grok (xAI)".to_owned(),
        scope: Some(Scope::Grok),
        grok: value.map(|value| Stamped {
            at_ms: fetched_at(),
            value,
        }),
        ..test_snapshot(status, false, &[])
    }
}

fn settings(plan: &str, on_demand_enabled: Option<bool>, usage_url: Option<&str>) -> Option<Settings> {
    Some(Settings {
        plan: Some(plan.to_owned()),
        on_demand_enabled,
        usage_url: usage_url.map(str::to_owned),
    })
}

fn test_grok() -> grok::Usage {
    grok::Usage {
        used_percent: Some(42.7),
        period: Some(PeriodKind::Weekly),
        resets_at_ms: Some(after_now(3 * MS_PER_DAY + 4 * MS_PER_HOUR)),
        products: vec![
            Product {
                name: "grok build".to_owned(),
                used_percent: 61.2,
            },
            Product {
                name: "chat".to_owned(),
                used_percent: 3.0,
            },
        ],
        prepaid_cents: Some(1250),
        on_demand_used_cents: Some(300),
        on_demand_cap_cents: Some(10000),
        settings: settings("SuperGrok Heavy", Some(true), None),
    }
}

#[test]
fn a_grok_plan_shows_its_periods_use_products_credits_and_pay_as_you_go() {
    let snapshot = grok_snapshot(Status::Ready, Some(test_grok()));
    let p = projection(&snapshot);
    assert!(shows_tables(&p) && is_grok(&p) && is_plan(&p) && !is_codex(&p));
    for width in TEST_WIDTHS {
        let screen = draw(&p, width, 40);
        assert_eq!(11, screen.count());
        assert!(screen.row(0).starts_with("usage: grok (xAI)"));
        assert!(screen.row(0).ends_with("updated 2m ago"));

        let limit = screen.row(2);
        assert!(limit.starts_with("limit"));
        let row = screen.row(3);
        assert!(row.starts_with("grok"));
        assert_eq!(ends(limit, "window"), ends(row, "7d"));
        assert_eq!(ends(limit, "used"), ends(row, "42%"));
        assert_eq!(starts(limit, "resets"), starts(row, "in 3d 4h"));

        let products = screen.row(5);
        assert!(products.starts_with("product"));
        assert!(screen.row(6).starts_with("grok build"));
        assert_eq!(ends(products, "used"), ends(screen.row(6), "61.2%"));
        assert_eq!(ends(products, "used"), ends(screen.row(7), "3.0%"));

        let plan = screen.row(9);
        assert!(plan.starts_with("plan"));
        assert!(screen.row(10).starts_with("SuperGrok Heavy"));
        assert_eq!(ends(plan, "credits"), ends(screen.row(10), "$12.50"));
        if width >= 47 {
            assert_eq!(
                starts(plan, "pay as you go"),
                starts(screen.row(10), "$3.00 of $100.00")
            );
        } else {
            assert!(!plan.contains("pay as you go"));
            assert!(!screen.row(10).contains("$3.00"));
        }
    }
}

#[test]
fn a_grok_plan_without_billing_data_or_managed_by_a_team_says_so_instead() {
    let empty = grok::Usage {
        used_percent: None,
        period: None,
        resets_at_ms: None,
        products: Vec::new(),
        prepaid_cents: None,
        on_demand_used_cents: None,
        on_demand_cap_cents: None,
        settings: settings("X Premium+", None, None),
    };
    let none = grok_snapshot(Status::Ready, Some(empty));
    let none_screen = draw(&projection(&none), 80, 40);
    assert_eq!(6, none_screen.count());
    assert_eq!("  no billing data for this plan", none_screen.row(2));
    assert!(none_screen.row(5).starts_with("X Premium+"));
    assert!(none_screen.row(5).ends_with("-   off"));

    let managed_value = grok::Usage {
        settings: settings("SuperGrok", None, Some("https://console.x.ai/team/usage")),
        ..test_grok()
    };
    let managed = grok_snapshot(Status::Ready, Some(managed_value));
    let managed_screen = draw(&projection(&managed), 80, 40);
    assert_eq!(
        "  usage is managed by your team: https://console.x.ai/team/usage",
        managed_screen.row(2)
    );
    assert!(managed_screen.find("limit").is_none() && managed_screen.find("product").is_none());

    let off_value = grok::Usage {
        settings: settings("SuperGrok", Some(false), None),
        ..test_grok()
    };
    let off = grok_snapshot(Status::Ready, Some(off_value));
    let off_screen = draw(&projection(&off), 80, 40);
    assert!(off_screen.row(10).ends_with("$12.50   off"));
}

#[test]
fn a_short_grok_terminal_drops_the_products_never_the_plan() {
    let snapshot = grok_snapshot(Status::Ready, Some(test_grok()));
    let p = projection(&snapshot);
    assert_eq!(11, desired_row_count(&p));
    let screen = draw(&p, 80, 8);
    assert!(screen.find("product").is_none());
    assert!(screen.row(3).starts_with("grok"));
    assert!(screen.row(6).starts_with("SuperGrok Heavy"));
}

#[test]
fn grok_states_name_grok() {
    let fetching = grok_snapshot(Status::Fetching, None);
    let first = draw(&projection(&fetching), 80, 40);
    assert_eq!("  fetching usage from Grok", first.row(2));

    let offline = grok_snapshot(Status::Failed(Failure::Network), Some(test_grok()));
    let screen = draw(&projection(&offline), 100, 40);
    assert!(screen.row(0).ends_with("couldn't reach Grok, last updated 2m ago"));

    let refused = grok_snapshot(Status::Failed(Failure::NotAvailable), Some(test_grok()));
    let refused_screen = draw(&projection(&refused), 120, 40);
    assert!(refused_screen.row(0).contains("usage isn't available for this plan"));
}

#[test]
fn codex_states_name_chatgpt_not_ai_gateway() {
    let fetching = codex_snapshot(Status::Fetching, None);
    let first = draw(&projection(&fetching), 80, 40);
    assert!(first.row(0).ends_with("fetching…"));
    assert_eq!("  fetching usage from ChatGPT", first.row(2));

    let offline = codex_snapshot(Status::Failed(Failure::Network), Some(codex_usage_of("pro")));
    let screen = draw(&projection(&offline), 100, 40);
    assert!(screen.row(0).ends_with("couldn't reach ChatGPT, last updated 2m ago"));

    let expired = test_snapshot(Status::Unavailable(Unavailable::RefreshNeeded), false, &[]);
    let expired_screen = draw(&projection(&expired), 80, 40);
    assert_eq!("usage: the sign-in needs a refresh", expired_screen.row(0));
    assert_eq!(
        "  (send a message to renew it, then reopen /usage)",
        expired_screen.row(2)
    );
}
