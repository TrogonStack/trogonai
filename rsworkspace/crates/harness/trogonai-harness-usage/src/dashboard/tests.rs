use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use bytes::Bytes;
use trogonai_harness_gateway::GatewayEndpoint;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{
    Clock, HttpError, HttpRequest, HttpResponse, HttpTransport, Mode, PrivateDirHandle, PrivateStore, Timer,
};
use trogonai_harness_types::gateway::Credential as Bearer;
use trogonai_harness_types::profile::Profile;

use super::*;
use crate::day::{MS_PER_DAY, MonthDay};
use crate::grok::PeriodKind;

const HOUR: i64 = 3_600_000;
const SECOND: i64 = 1000;
const NOW: i64 = 20737 * MS_PER_DAY + 3 * HOUR;

const GATEWAY: &str = "http://127.0.0.1:9101";
const VERCEL_API: &str = "http://127.0.0.1:9102";
const CHATGPT: &str = "http://127.0.0.1:9103";
const GROK: &str = "http://127.0.0.1:9104";

const TODAY_BODY: &str =
    r#"{"results":[{"model":"anthropic/claude-opus-5.5","request_count":10,"input_tokens":5,"total_cost":2.5}]}"#;
const WINDOW_BODY: &str = r#"{"results":[{"model":"anthropic/claude-opus-5.5","request_count":90,"total_cost":40},{"model":"openai/gpt-5.6-luna","request_count":7,"total_cost":0.5}]}"#;
const BUDGET_BODY: &str =
    r#"{"users":[{"budget":{"limitAmount":31600,"currentSpend":6596.55,"refreshPeriod":"monthly"}}]}"#;
const CODEX_BODY: &str = r#"{"plan_type":"plus","rate_limit":{"allowed":true,"limit_reached":false,"primary_window":{"used_percent":42,"limit_window_seconds":18000,"reset_after_seconds":600,"reset_at":null}},"credits":{"has_credits":false,"unlimited":false,"balance":null}}"#;
const PROFILE_BODY: &str = concat!(
    r#"{"profile":{"display_name":"samdoe"},"stats":{"lifetime_tokens":1000,"#,
    r#""daily_usage_buckets":[{"start_date":"2026-10-11","tokens":40},{"start_date":"2026-10-06","tokens":2}],"#,
    r#""top_invocations":[{"type":"skill","skill_name":"trogonai-review","invocations":3}]},"#,
    r#""metadata":{"stats_as_of":"2026-10-11"}}"#
);
const BREAKDOWN_BODY: &str = concat!(
    r#"{"data":["#,
    r#"{"date":"2026-10-05","product_surface_usage_values":{"desktop_app":4},"models":[{"model":"gpt-6-astra","speed":"fast","credits":4}]},"#,
    r#"{"date":"2026-10-11","product_surface_usage_values":{"cli":4},"models":[{"model":"gpt-6.1-sol","speed":"fast","credits":3},{"model":"gpt-6.1-sol","speed":"standard","credits":1}]}],"#,
    r#""units":"percent","group_by":"day"}"#
);
const GROK_BILLING_BODY: &str = concat!(
    r#"{"config":{"creditUsagePercent":42.5,"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY","end":"2026-10-15T00:00:00Z"},"#,
    r#""productUsage":[{"product":"PRODUCT_GROK_BUILD","usagePercent":61.2}],"prepaidBalance":{"val":1250},"onDemandCap":{"val":10000},"onDemandUsed":{}}}"#
);
const GROK_SETTINGS_BODY: &str = r#"{"subscription_tier_display":"SuperGrok","on_demand_enabled":true}"#;

#[derive(Debug, Clone)]
struct Sent {
    path: String,
    team: bool,
    account: bool,
}

struct Script {
    now_ms: i64,
    status: u16,
    profile_status: u16,
    settings_status: u16,
    held: bool,
    sent: Vec<Sent>,
}

/// The services and the wall clock one the runtime process sees.
struct FakeGateway {
    script: Mutex<Script>,
    released: Condvar,
}

impl FakeGateway {
    fn at(now_ms: i64) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(Script {
                now_ms,
                status: 200,
                profile_status: 200,
                settings_status: 200,
                held: false,
                sent: Vec::new(),
            }),
            released: Condvar::new(),
        })
    }

    fn new() -> Arc<Self> {
        Self::at(NOW)
    }

    fn script(&self) -> std::sync::MutexGuard<'_, Script> {
        self.script.lock().unwrap()
    }

    fn now_ms(&self) -> i64 {
        self.script().now_ms
    }

    fn set_now(&self, now_ms: i64) {
        self.script().now_ms = now_ms;
    }

    fn advance(&self, ms: i64) {
        self.script().now_ms += ms;
    }

    fn count(&self) -> usize {
        self.script().sent.len()
    }

    fn sent(&self, i: usize) -> Sent {
        self.script().sent[i].clone()
    }

    fn path(&self, i: usize) -> String {
        self.sent(i).path
    }

    fn hold(&self, held: bool) {
        self.script().held = held;
        self.released.notify_all();
    }

    fn host(self: &Arc<Self>, home: Option<&Arc<MemoryPrivateDir>>) -> Host {
        Host {
            transport: Arc::clone(self) as Arc<dyn HttpTransport>,
            clock: Arc::clone(self) as Arc<dyn Clock>,
            timer: Arc::new(NeverTimer),
            home: home.map(|dir| PrivateStore::new(Arc::clone(dir) as Arc<dyn PrivateDirHandle>)),
            origins: Origins::resolve(
                GatewayEndpoint::from_override(GATEWAY).unwrap(),
                Some(VERCEL_API),
                Some(CHATGPT),
                Some(GROK),
            ),
            local: None,
        }
    }

    fn reply(&self, request: &HttpRequest) -> (u16, &'static str) {
        let mut script = self.script.lock().unwrap();
        while script.held {
            script = self.released.wait(script).unwrap();
        }
        let (origin, path) = [GATEWAY, VERCEL_API, CHATGPT, GROK]
            .into_iter()
            .find_map(|origin| Some((origin, request.url.strip_prefix(origin)?)))
            .expect("every request goes to a known service");
        script.sent.push(Sent {
            path: path.to_owned(),
            team: request.headers.contains_key("x-vercel-ai-gateway-team"),
            account: request.headers.contains_key("chatgpt-account-id") || request.headers.contains_key("x-userid"),
        });
        if path == codex::PROFILE_PATH {
            return (script.profile_status, PROFILE_BODY);
        }
        if path.starts_with(codex::BREAKDOWN_PATH) {
            return (200, BREAKDOWN_BODY);
        }
        if origin == GROK {
            return if path == grok::SETTINGS_PATH {
                (script.settings_status, GROK_SETTINGS_BODY)
            } else {
                (script.status, GROK_BILLING_BODY)
            };
        }
        let body = if origin == CHATGPT {
            CODEX_BODY
        } else if origin == VERCEL_API {
            BUDGET_BODY
        } else if path.contains("start_date=2026-10-11") {
            TODAY_BODY
        } else {
            WINDOW_BODY
        };
        (script.status, body)
    }
}

impl Clock for FakeGateway {
    fn now(&self) -> SystemTime {
        let ms = u64::try_from(self.now_ms()).unwrap();
        SystemTime::UNIX_EPOCH + Duration::from_millis(ms)
    }

    fn elapsed(&self) -> Duration {
        Duration::ZERO
    }
}

#[async_trait]
impl HttpTransport for FakeGateway {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let (status, body) = self.reply(&request);
        Ok(HttpResponse {
            status,
            headers: std::collections::BTreeMap::new(),
            body: Box::pin(futures_util::stream::once(async move {
                Ok(Bytes::from_static(body.as_bytes()))
            })),
        })
    }
}

struct NeverTimer;

#[async_trait]
impl Timer for NeverTimer {
    async fn sleep(&self, _duration: Duration) {
        futures_util::future::pending::<()>().await;
    }
}

fn home() -> Arc<MemoryPrivateDir> {
    let dir = MemoryPrivateDir::new();
    dir.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    dir
}

fn cache_dir(home: &MemoryPrivateDir) -> Arc<MemoryPrivateDir> {
    home.dir(Profile::DIR_NAME)
        .and_then(|trogonai| trogonai.dir(cache::DIR_NAME))
        .expect("a store made the cache directory")
}

fn credential(
    scope: Scope,
    bearer: &str,
    team: Option<&str>,
    subject: &str,
    account_id: Option<&str>,
    label: &str,
) -> Credential {
    Credential {
        scope,
        bearer: Bearer::new(bearer).unwrap(),
        team: team.map(str::to_owned),
        subject: subject.to_owned(),
        account_id: account_id.map(str::to_owned),
        label: label.to_owned(),
    }
}

fn member() -> Credential {
    credential(
        Scope::Member,
        "vca_token",
        Some("r-team"),
        "r-acct",
        None,
        "team-one (trogonai-agent login)",
    )
}

fn api_key() -> Credential {
    credential(Scope::ApiKey, "vck_key", None, "vck_key", None, "")
}

fn chatgpt() -> Credential {
    credential(
        Scope::Codex,
        "chatgpt_token",
        None,
        "acct_9",
        Some("acct_9"),
        "codex (ChatGPT)",
    )
}

fn xai() -> Credential {
    credential(Scope::Grok, "grok_token", None, "user_7", Some("user_7"), "grok (xAI)")
}

fn at(ms: i64) -> Option<UnixMillis> {
    Some(UnixMillis::new(ms))
}

fn close_to(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() < 1e-9
}

#[test]
fn opening_shows_the_cache_at_once_and_fills_it_from_ai_gateway_in_the_background() {
    let home = home();
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(Some(&home)));

    dashboard.open(Some(&member()));
    dashboard.wait_for_fetch();
    assert_eq!(gateway.count(), 4);
    assert_eq!(
        gateway.path(0),
        "/v1/report?start_date=2026-10-11&end_date=2026-10-11&group_by=model&metered_scope=user"
    );
    assert!(gateway.sent(0).team);
    assert_eq!(
        gateway.path(3),
        "/ai-gateway/usage-report?teamId=r-team&scope=user&start=2026-10-11&end=2026-10-11"
    );

    let snap = dashboard.snapshot();
    assert_eq!(snap.status, Status::Ready);
    assert_eq!(snap.label, "team-one (trogonai-agent login)");
    assert!(close_to(snap.of(Period::Today).totals.total_cost, 2.5));
    assert!(close_to(snap.of(Period::Days7).totals.total_cost, 43.0));
    assert!(close_to(snap.of(Period::Month).totals.total_cost, 43.0));
    assert_eq!(snap.of(Period::Days7).models.len(), 2);
    assert!(close_to(snap.budget().unwrap().spent, 6596.55));
    assert_eq!(
        snap.budget_reset_day().unwrap().month_day(),
        MonthDay {
            year: 2026,
            month: 11,
            day: 1
        }
    );

    let other_gateway = FakeGateway::at(NOW + SECOND);
    let other = Dashboard::new(other_gateway.host(Some(&home)));
    other.open(Some(&member()));
    assert!(close_to(other.snapshot().of(Period::Today).totals.total_cost, 2.5));
    other.wait_for_fetch();
    assert_eq!(other_gateway.count(), 2);
}

#[test]
fn a_dashboard_reads_what_another_trogonai_process_stored_since() {
    let home = home();
    let first_gateway = FakeGateway::at(20736 * MS_PER_DAY + 23 * HOUR);
    let first = Dashboard::new(first_gateway.host(Some(&home)));
    first.open(Some(&api_key()));
    first.wait_for_fetch();
    assert_eq!(first_gateway.count(), 3);
    first.close();

    let second_gateway = FakeGateway::new();
    let second = Dashboard::new(second_gateway.host(Some(&home)));
    second.open(Some(&api_key()));
    second.wait_for_fetch();
    assert_eq!(second_gateway.count(), 3);

    first_gateway.set_now(second_gateway.now_ms() + 30 * SECOND);
    first_gateway.script().status = 500;
    first.open(Some(&api_key()));
    first.wait_for_fetch();
    assert_eq!(first_gateway.count(), 4);
    assert_eq!(
        first.snapshot().of(Period::Today).fetched_at,
        at(second_gateway.now_ms())
    );

    second_gateway.advance(MS_PER_DAY);
    assert!(second.refresh());
    second.wait_for_fetch();
    first_gateway.set_now(second_gateway.now_ms() + 30 * SECOND);
    first_gateway.script().status = 200;
    assert_eq!(
        first.snapshot().of(Period::Today).fetched_at,
        at(second_gateway.now_ms())
    );

    second_gateway.advance(MS_PER_DAY);
    assert!(second.refresh());
    second.wait_for_fetch();
    first_gateway.set_now(second_gateway.now_ms() + 30 * SECOND);
    assert!(first.refresh());
    first.wait_for_fetch();
    assert_eq!(first_gateway.count(), 5);
}

#[test]
fn a_first_fetch_creates_a_private_profile_directory_for_its_cache() {
    let home = MemoryPrivateDir::new();
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(Some(&home)));

    dashboard.open(Some(&api_key()));
    dashboard.wait_for_fetch();
    assert_eq!(dashboard.snapshot().status, Status::Ready);
    let identity = Identity::of(Scope::ApiKey, "vck_key", "");
    assert_eq!(
        cache_dir(&home).mode_of(&format!("{}.json", identity.as_str())),
        Some(Mode::PRIVATE_FILE)
    );
}

#[test]
fn a_codex_sign_in_reads_its_plans_limits_from_chatgpt() {
    let home = home();
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(Some(&home)));

    dashboard.open(Some(&chatgpt()));
    dashboard.wait_for_fetch();
    assert_eq!(gateway.count(), 3);
    assert_eq!(gateway.path(0), "/backend-api/wham/usage");
    assert_eq!(gateway.path(1), "/backend-api/wham/profiles/me");
    assert_eq!(
        gateway.path(2),
        "/backend-api/wham/usage/daily-token-usage-breakdown?start_date=2026-10-01"
    );
    for i in 0..3 {
        let sent = gateway.sent(i);
        assert!(sent.account && !sent.team);
    }

    let snap = dashboard.snapshot();
    assert_eq!(snap.scope, Some(Scope::Codex));
    assert_eq!(snap.status, Status::Ready);
    let limits = &snap.codex.as_ref().unwrap().value;
    assert_eq!(limits.plan, "plus");
    let primary = limits.limits[0].primary.as_ref().unwrap();
    assert!(close_to(primary.used_percent, 42.0));
    assert_eq!(primary.resets_at_ms, Some(NOW + 600_000));
    assert_eq!(snap.codex.as_ref().map(|c| c.at_ms), snap.fetched_at());
    assert!(snap.of(Period::Month).models.is_empty());
    let profile = limits.profile.as_ref().unwrap();
    assert_eq!(profile.name.as_deref(), Some("samdoe"));
    assert_eq!(profile.lifetime_tokens, Some(1000));
    assert_eq!(snap.codex_tokens(Period::Today), Some(40));
    assert_eq!(snap.codex_tokens(Period::Days7), Some(42));
    assert_eq!(snap.codex_tokens(Period::Month), Some(42));
    let today_models = snap.codex_model_shares(Period::Today);
    assert_eq!(today_models.len(), 2);
    assert!(close_to(today_models[0].percent, 75.0));
    let week_models = snap.codex_model_shares(Period::Days7);
    assert_eq!(week_models[0].name, "gpt-6-astra");
    assert!(close_to(week_models[0].percent, 50.0));
    let surfaces = snap.codex_surface_shares(Period::Month);
    assert_eq!(surfaces[0].name, "cli");
    assert_eq!(surfaces[1].name, "desktop app");

    let other_gateway = FakeGateway::at(NOW + SECOND);
    let other = Dashboard::new(other_gateway.host(Some(&home)));
    other.open(Some(&chatgpt()));
    assert_eq!(other.snapshot().codex.unwrap().value.plan, "plus");
    other.wait_for_fetch();

    dashboard.close();
    dashboard.open(Some(&member()));
    let gateway_snap = dashboard.snapshot();
    assert!(gateway_snap.codex.is_none());
    assert_eq!(gateway_snap.scope, Some(Scope::Member));
    dashboard.wait_for_fetch();
}

#[test]
fn a_failed_codex_activity_request_keeps_the_limits_and_the_stored_activity() {
    let home = home();
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(Some(&home)));

    dashboard.open(Some(&chatgpt()));
    dashboard.wait_for_fetch();
    gateway.script().profile_status = 500;
    gateway.advance(policy::FLOOR_MS);
    assert!(dashboard.refresh());
    dashboard.wait_for_fetch();
    assert_eq!(gateway.count(), 6);

    let snap = dashboard.snapshot();
    assert_eq!(snap.status, Status::Ready);
    let codex = snap.codex.unwrap();
    assert_eq!(codex.at_ms, UnixMillis::new(gateway.now_ms()));
    assert_eq!(codex.value.profile.unwrap().lifetime_tokens, Some(1000));
}

#[test]
fn a_grok_sign_in_reads_its_plans_billing_and_name_from_the_grok_proxy() {
    let home = home();
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(Some(&home)));

    dashboard.open(Some(&xai()));
    dashboard.wait_for_fetch();
    assert_eq!(gateway.count(), 2);
    assert_eq!(gateway.path(0), "/billing?format=credits");
    assert_eq!(gateway.path(1), "/settings");
    for i in 0..2 {
        let sent = gateway.sent(i);
        assert!(sent.account && !sent.team);
    }

    let snap = dashboard.snapshot();
    assert_eq!(snap.scope, Some(Scope::Grok));
    assert_eq!(snap.status, Status::Ready);
    let grok = snap.grok.as_ref().unwrap();
    let usage = &grok.value;
    assert_eq!(usage.used_percent, Some(42.5));
    assert_eq!(usage.period, Some(PeriodKind::Weekly));
    assert_eq!(usage.resets_at_ms, Some(20741 * MS_PER_DAY));
    assert_eq!(usage.products[0].name, "grok build");
    assert_eq!(usage.on_demand_used_cents, Some(0));
    assert_eq!(usage.plan(), Some("SuperGrok"));
    assert_eq!(Some(grok.at_ms), snap.fetched_at());
    assert!(snap.codex.is_none());
    assert!(snap.of(Period::Month).models.is_empty());

    gateway.script().settings_status = 500;
    gateway.advance(policy::FLOOR_MS);
    assert!(dashboard.refresh());
    dashboard.wait_for_fetch();
    assert_eq!(gateway.count(), 4);
    let again = dashboard.snapshot();
    assert_eq!(again.status, Status::Ready);
    let grok = again.grok.unwrap();
    assert_eq!(grok.at_ms, UnixMillis::new(gateway.now_ms()));
    assert_eq!(grok.value.plan(), Some("SuperGrok"));

    gateway.script().status = 401;
    gateway.advance(policy::FLOOR_MS);
    assert!(dashboard.refresh());
    dashboard.wait_for_fetch();
    let refused = dashboard.snapshot();
    assert_eq!(refused.status, Status::Failed(Failure::Refused));
    assert_eq!(refused.grok.unwrap().value.used_percent, Some(42.5));
}

#[test]
fn the_floor_holds_opening_and_the_15_minute_timer_never_a_manual_refresh() {
    let home = home();
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(Some(&home)));

    dashboard.open(Some(&api_key()));
    dashboard.wait_for_fetch();
    assert_eq!(gateway.count(), 3);
    assert!(!gateway.sent(0).team);
    assert!(gateway.path(0).ends_with("&api_key_id=self"));

    gateway.advance(30 * SECOND);
    dashboard.tick();
    assert_eq!(gateway.count(), 3);
    assert!(dashboard.refresh());
    dashboard.wait_for_fetch();
    assert_eq!(gateway.count(), 4);
    assert!(dashboard.refresh());
    dashboard.wait_for_fetch();
    assert_eq!(gateway.count(), 5);
    dashboard.close();
    dashboard.open(Some(&api_key()));
    assert_eq!(gateway.count(), 5);

    gateway.advance(policy::TIMER_MS - 1);
    dashboard.tick();
    assert_eq!(gateway.count(), 5);
    gateway.advance(1);
    dashboard.tick();
    dashboard.wait_for_fetch();
    assert_eq!(gateway.count(), 6);

    dashboard.close();
    gateway.advance(policy::TIMER_MS);
    dashboard.tick();
    dashboard.wait_for_fetch();
    assert_eq!(gateway.count(), 6);
}

#[test]
fn a_refused_refresh_keeps_the_cached_numbers_and_says_why() {
    let home = home();
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(Some(&home)));
    dashboard.open(Some(&member()));
    dashboard.wait_for_fetch();

    gateway.script().status = 403;
    gateway.advance(policy::FLOOR_MS);
    assert!(dashboard.refresh());
    dashboard.wait_for_fetch();
    let today = dashboard.snapshot();
    assert_eq!(today.status, Status::Failed(Failure::Refused));
    assert!(close_to(today.of(Period::Today).totals.total_cost, 2.5));
}

#[test]
fn another_sign_in_never_shows_the_previous_ones_numbers() {
    let home = home();
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(Some(&home)));
    dashboard.open(Some(&member()));
    dashboard.wait_for_fetch();

    dashboard.close();
    dashboard.open(Some(&credential(
        Scope::Member,
        "vca_other",
        Some("r-team"),
        "s-acct",
        None,
        "",
    )));
    let other = dashboard.snapshot();
    assert!(other.of(Period::Today).models.is_empty());
    assert_eq!(other.label, "");
    dashboard.wait_for_fetch();

    dashboard.open(None);
    let none = dashboard.snapshot();
    assert_eq!(none.status, Status::Unavailable(Unavailable::NoGatewaySignIn));
    assert!(none.of(Period::Month).models.is_empty());

    dashboard.open(Some(&credential(Scope::Member, "vca_token", None, "r-acct", None, "")));
    assert_eq!(dashboard.snapshot().status, Status::Unavailable(Unavailable::NoTeam));

    dashboard.open_unavailable(Unavailable::UnsupportedProvider);
    let elsewhere = dashboard.snapshot();
    assert_eq!(elsewhere.status, Status::Unavailable(Unavailable::UnsupportedProvider));
    assert!(elsewhere.of(Period::Month).models.is_empty());
}

#[test]
fn a_clock_corrected_backward_does_not_freeze_usage() {
    let home = home();
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(Some(&home)));

    gateway.set_now(NOW + MS_PER_DAY);
    dashboard.open(Some(&api_key()));
    dashboard.wait_for_fetch();
    dashboard.close();

    gateway.set_now(NOW);
    let before = gateway.count();
    dashboard.open(Some(&api_key()));
    dashboard.wait_for_fetch();
    assert_eq!(gateway.count() - before, 3);
    let shown = dashboard.snapshot();
    assert_eq!(shown.status, Status::Ready);
    assert!(shown.of(Period::Today).today_current);
    assert_eq!(shown.of(Period::Today).fetched_at, at(NOW));
    assert!(shown.of(Period::Days7).finished_current);

    gateway.set_now(NOW + 2 * 60 * SECOND);
    let again = gateway.count();
    assert!(dashboard.refresh());
    dashboard.wait_for_fetch();
    assert_eq!(gateway.count() - again, 1);
}

#[test]
fn an_unreadable_cache_file_keeps_the_finished_days_on_screen_and_in_the_file() {
    let home = home();
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(Some(&home)));
    dashboard.open(Some(&api_key()));
    dashboard.wait_for_fetch();

    let identity = Identity::of(Scope::ApiKey, "vck_key", "");
    cache_dir(&home).put_file(
        &format!("{}.json", identity.as_str()),
        br#"{"schema_version":3}"#.to_vec(),
        Mode::PRIVATE_FILE,
    );

    gateway.advance(2 * 60 * SECOND);
    let before = gateway.count();
    assert!(dashboard.refresh());
    dashboard.wait_for_fetch();
    assert_eq!(gateway.count() - before, 1);
    let shown = dashboard.snapshot();
    assert!(shown.of(Period::Days7).finished_current);
    assert!(shown.of(Period::Days7).totals.total_cost > 40.0);

    let other = Dashboard::new(FakeGateway::at(gateway.now_ms()).host(Some(&home)));
    other.open(Some(&api_key()));
    assert!(other.snapshot().of(Period::Days7).finished_current);
}

#[test]
fn a_cache_that_cannot_be_written_still_shows_what_was_fetched() {
    let home = home();
    home.dir(Profile::DIR_NAME)
        .unwrap()
        .put_file(cache::DIR_NAME, b"not a directory".to_vec(), Mode::PRIVATE_FILE);
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(Some(&home)));

    dashboard.open(Some(&api_key()));
    dashboard.wait_for_fetch();
    let shown = dashboard.snapshot();
    assert_eq!(shown.status, Status::Ready);
    assert!(shown.of(Period::Today).today_current);
    assert!(shown.of(Period::Days7).finished_current);
}

#[test]
fn a_dashboard_never_shows_less_than_it_had_when_the_file_goes_back() {
    let home = home();
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(Some(&home)));
    dashboard.open(Some(&api_key()));
    dashboard.wait_for_fetch();

    let identity = Identity::of(Scope::ApiKey, "vck_key", "");
    let older = cache::encode(
        &identity,
        &Entry {
            today: Some(Today {
                day: UtcDay::of(UnixMillis::new(NOW)),
                at_ms: UnixMillis::new(NOW - HOUR),
                models: Vec::new(),
            }),
            ..Entry::default()
        },
    );
    cache_dir(&home).put_file(&format!("{}.json", identity.as_str()), older, Mode::PRIVATE_FILE);

    let shown = dashboard.snapshot();
    assert_eq!(shown.of(Period::Today).fetched_at, at(NOW));
    assert!(shown.of(Period::Days7).finished_current);
}

#[test]
fn a_provider_switch_fetches_the_new_sign_in_at_once_and_a_manual_refresh_works_for_it() {
    let home = home();
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(Some(&home)));
    dashboard.open(Some(&member()));
    dashboard.wait_for_fetch();

    dashboard.close();
    gateway.advance(5 * SECOND);
    let before_switch = gateway.count();
    dashboard.open(Some(&chatgpt()));
    dashboard.wait_for_fetch();
    assert!(gateway.count() > before_switch);
    assert_eq!(dashboard.snapshot().codex.map(|c| c.at_ms), at(gateway.now_ms()));

    gateway.advance(5 * SECOND);
    let before_refresh = gateway.count();
    assert!(dashboard.refresh());
    dashboard.wait_for_fetch();
    assert!(gateway.count() > before_refresh);
}

#[test]
fn a_sign_in_that_arrives_during_another_fetch_gets_its_fetch_when_that_one_ends() {
    let home = home();
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(Some(&home)));
    gateway.hold(true);
    dashboard.open(Some(&member()));

    dashboard.close();
    dashboard.open(Some(&chatgpt()));
    gateway.hold(false);
    dashboard.wait_for_fetch();
    assert!(dashboard.snapshot().codex.is_none());

    dashboard.tick();
    dashboard.wait_for_fetch();
    assert_eq!(dashboard.snapshot().codex.map(|c| c.at_ms), at(gateway.now_ms()));
    let fetched = gateway.count();
    dashboard.tick();
    dashboard.wait_for_fetch();
    assert_eq!(gateway.count(), fetched);
}

#[test]
fn without_a_usable_home_a_fetch_still_shows() {
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(None));
    dashboard.open(Some(&api_key()));
    dashboard.wait_for_fetch();
    assert_eq!(dashboard.snapshot().of(Period::Today).fetched_at, at(NOW));
}

#[derive(Default)]
struct FakeLedger {
    records: Mutex<Vec<trogonai_harness_types::GenerationRecord>>,
    since: Option<i64>,
    reads: Mutex<usize>,
    broken: bool,
    gate: Option<Arc<Gate>>,
}

#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    opened: Condvar,
}

impl Gate {
    fn pass(&self) {
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.opened.wait(open).unwrap();
        }
    }

    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.opened.notify_all();
    }
}

#[async_trait(?Send)]
impl Ledger for FakeLedger {
    async fn record(
        &self,
        _sign_in: &LocalSignIn,
        completion: &local::Completion,
        _cancel: &CancelToken,
    ) -> Result<(), local::LedgerUnavailable> {
        let mut records = self.records.lock().unwrap();
        let id = format!("gen_01ARZ3NDEKTSV4RRFFQ69G5FA{}", records.len());
        records.push(trogonai_harness_types::GenerationRecord {
            id: trogonai_harness_types::GenerationId::parse(&id).unwrap(),
            created_at: trogonai_harness_types::GatewayTimestamp::from_millis(NOW - HOUR),
            model: completion.model().clone(),
            cost: trogonai_harness_types::GenerationCost::FREE,
            tokens: completion.tokens(),
            billable_web_search_calls: 0,
        });
        Ok(())
    }

    async fn read(
        &self,
        _sign_in: &LocalSignIn,
        _cancel: &CancelToken,
    ) -> Result<local::LocalRecord, local::LedgerUnavailable> {
        if let Some(gate) = &self.gate {
            gate.pass();
        }
        *self.reads.lock().unwrap() += 1;
        if self.broken {
            return Err(local::LedgerUnavailable::because("the record is corrupt"));
        }
        Ok(local::LocalRecord {
            since: self.since.map(UnixMillis::new),
            completions: self.records.lock().unwrap().clone(),
        })
    }
}

fn local_sign_in() -> LocalSignIn {
    LocalSignIn::of(
        trogonai_harness_types::config::CredentialSource::Configured,
        trogonai_harness_types::ProviderId::Gateway,
    )
    .unwrap()
}

fn with_ledger(mut host: Host, ledger: &Arc<FakeLedger>) -> Host {
    host.local = Some(Arc::clone(ledger) as Arc<dyn Ledger>);
    host
}

fn completion(model: &str, input: u64, output: u64) -> local::Completion {
    local::Completion::new(
        trogonai_harness_types::ModelId::new(model).unwrap(),
        Some(input),
        Some(output),
        None,
    )
    .unwrap()
}

fn record(ledger: &FakeLedger, completion: &local::Completion) {
    block_on(ledger.record(&local_sign_in(), completion, &CancelToken::new())).unwrap();
}

#[test]
fn a_sign_in_without_usage_reports_shows_what_trogonai_recorded_locally() {
    let gateway = FakeGateway::new();
    let ledger = Arc::new(FakeLedger::default());
    let sign_in = local_sign_in();
    let completion = local::Completion::new(
        trogonai_harness_types::ModelId::new("acme/model-1").unwrap(),
        Some(120),
        Some(30),
        Some(10),
    )
    .unwrap();
    record(&ledger, &completion);
    let dashboard = Dashboard::new(with_ledger(gateway.host(None), &ledger));

    dashboard.open_local(&sign_in);
    dashboard.wait_for_fetch();
    let snap = dashboard.snapshot();
    assert_eq!(snap.status, Status::Ready);
    assert_eq!(snap.scope, Some(Scope::Local));
    assert_eq!(snap.label, sign_in.label());
    let today = snap.of(Period::Today);
    assert_eq!(today.totals.request_count, 1);
    assert_eq!(today.totals.total_tokens(), 150);
    assert_eq!(today.totals.reasoning_tokens, 10);
    assert_eq!(today.models[0].model, "acme/model-1");

    record(&ledger, &completion);
    assert!(dashboard.refresh());
    dashboard.wait_for_fetch();
    assert_eq!(dashboard.snapshot().of(Period::Today).totals.request_count, 2);
    assert_eq!(gateway.count(), 0);
}

#[test]
fn the_local_record_is_read_off_the_calling_thread() {
    let gateway = FakeGateway::new();
    let gate = Arc::new(Gate::default());
    let ledger = Arc::new(FakeLedger {
        gate: Some(Arc::clone(&gate)),
        ..FakeLedger::default()
    });
    record(&ledger, &completion("acme/model-1", 1, 1));
    let dashboard = Dashboard::new(with_ledger(gateway.host(None), &ledger));

    dashboard.open_local(&local_sign_in());
    let snap = dashboard.snapshot();
    assert_eq!(snap.status, Status::Fetching);
    assert_eq!(snap.of(Period::Today).totals.request_count, 0);

    gate.release();
    dashboard.wait_for_fetch();
    let snap = dashboard.snapshot();
    assert_eq!(snap.status, Status::Ready);
    assert_eq!(snap.of(Period::Today).totals.request_count, 1);
}

#[test]
fn an_open_local_dashboard_picks_up_new_completions_on_its_own() {
    let gateway = FakeGateway::new();
    let ledger = Arc::new(FakeLedger::default());
    record(&ledger, &completion("acme/model-1", 1, 1));
    let dashboard = Dashboard::new(with_ledger(gateway.host(None), &ledger));
    dashboard.open_local(&local_sign_in());
    dashboard.wait_for_fetch();

    record(&ledger, &completion("acme/model-1", 1, 1));
    dashboard.tick();
    dashboard.wait_for_fetch();
    assert_eq!(*ledger.reads.lock().unwrap(), 1);

    gateway.advance(policy::LOCAL_MS);
    dashboard.tick();
    dashboard.wait_for_fetch();
    assert_eq!(*ledger.reads.lock().unwrap(), 2);
    assert_eq!(dashboard.snapshot().of(Period::Today).totals.request_count, 2);

    dashboard.close();
    gateway.advance(policy::LOCAL_MS);
    dashboard.tick();
    dashboard.wait_for_fetch();
    assert_eq!(*ledger.reads.lock().unwrap(), 2);
}

#[test]
fn local_models_are_ordered_by_tokens() {
    let gateway = FakeGateway::new();
    let ledger = Arc::new(FakeLedger::default());
    record(&ledger, &completion("acme/a-small", 1, 1));
    record(&ledger, &completion("acme/b-large", 500, 20));
    record(&ledger, &completion("acme/c-medium", 50, 5));
    let dashboard = Dashboard::new(with_ledger(gateway.host(None), &ledger));

    dashboard.open_local(&local_sign_in());
    dashboard.wait_for_fetch();
    let models: Vec<_> = dashboard
        .snapshot()
        .of(Period::Today)
        .models
        .iter()
        .map(|row| row.model.clone())
        .collect();
    assert_eq!(models, ["acme/b-large", "acme/c-medium", "acme/a-small"]);
}

#[test]
fn a_local_record_shows_when_it_starts() {
    let gateway = FakeGateway::new();
    let ledger = Arc::new(FakeLedger {
        since: Some(NOW - 2 * MS_PER_DAY),
        ..FakeLedger::default()
    });
    let dashboard = Dashboard::new(with_ledger(gateway.host(None), &ledger));

    dashboard.open_local(&local_sign_in());
    dashboard.wait_for_fetch();
    let snap = dashboard.snapshot();
    let since = UtcDay::of(UnixMillis::new(NOW - 2 * MS_PER_DAY));
    assert_eq!(snap.recorded_since(Period::Days7), Some(since));
    assert_eq!(snap.recorded_since(Period::Today), None);
}

#[test]
fn a_provider_sign_in_never_reads_the_local_record() {
    let gateway = FakeGateway::new();
    let ledger = Arc::new(FakeLedger::default());
    let dashboard = Dashboard::new(with_ledger(gateway.host(Some(&home())), &ledger));

    dashboard.open(Some(&member()));
    dashboard.wait_for_fetch();
    dashboard.refresh();
    dashboard.wait_for_fetch();
    gateway.advance(policy::LOCAL_MS);
    dashboard.tick();
    dashboard.wait_for_fetch();
    let snap = dashboard.snapshot();
    assert_eq!(snap.scope, Some(Scope::Member));
    assert_eq!(snap.local_since, None);
    assert_eq!(*ledger.reads.lock().unwrap(), 0);
    assert!(ledger.records.lock().unwrap().is_empty());
}

#[test]
fn a_local_record_that_cannot_be_read_says_so() {
    let gateway = FakeGateway::new();
    let ledger = Arc::new(FakeLedger {
        broken: true,
        ..FakeLedger::default()
    });
    let dashboard = Dashboard::new(with_ledger(gateway.host(None), &ledger));

    dashboard.open_local(&local_sign_in());
    dashboard.wait_for_fetch();
    assert_eq!(dashboard.snapshot().status, Status::Failed(Failure::Ledger));
}

#[test]
fn without_a_ledger_a_sign_in_without_usage_reports_stays_unsupported() {
    let gateway = FakeGateway::new();
    let dashboard = Dashboard::new(gateway.host(None));

    dashboard.open_local(&local_sign_in());
    let snap = dashboard.snapshot();
    assert_eq!(snap.status, Status::Unavailable(Unavailable::UnsupportedProvider));
    assert_eq!(snap.scope, None);
}

#[test]
fn a_provider_sign_in_after_a_local_one_drops_the_local_numbers() {
    let gateway = FakeGateway::new();
    let ledger = Arc::new(FakeLedger::default());
    let sign_in = local_sign_in();
    record(&ledger, &completion("acme/model-1", 1, 1));
    let dashboard = Dashboard::new(with_ledger(gateway.host(None), &ledger));

    dashboard.open_local(&sign_in);
    dashboard.open(Some(&member()));
    dashboard.wait_for_fetch();
    dashboard.tick();
    dashboard.wait_for_fetch();
    let snap = dashboard.snapshot();
    assert_eq!(snap.scope, Some(Scope::Member));
    assert_eq!(snap.label, "team-one (trogonai-agent login)");
    assert!(
        snap.of(Period::Today)
            .models
            .iter()
            .all(|row| row.model != "acme/model-1")
    );
}

const PLAN_URL: &str = "http://127.0.0.1:9105/v1/usage";
const PLAN_BODY: &str = r#"{"usage":{"rolling":{"status":"ok","percent":30,"resetsAt":"2026-10-11T08:00:00.000Z"},"weekly":{"status":"rate-limited","percent":100,"resetsAt":"2026-10-12T00:00:00.000Z"},"monthly":{"status":"ok","percent":50,"resetsAt":"2026-11-01T00:00:00.000Z"}}}"#;

/// A provider's usage endpoint: answers every request with one status and
/// body, and keeps the authorization each request carried.
struct PlanEndpoint {
    status: u16,
    body: &'static str,
    seen: Mutex<Vec<(String, Option<String>)>>,
}

impl PlanEndpoint {
    fn answering(status: u16, body: &'static str) -> Arc<Self> {
        Arc::new(Self {
            status,
            body,
            seen: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl HttpTransport for PlanEndpoint {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.seen
            .lock()
            .unwrap()
            .push((request.url.clone(), request.headers.get("authorization").cloned()));
        let body = self.body;
        Ok(HttpResponse {
            status: self.status,
            headers: std::collections::BTreeMap::new(),
            body: Box::pin(futures_util::stream::once(async move {
                Ok(Bytes::from_static(body.as_bytes()))
            })),
        })
    }
}

fn plan_host(endpoint: &Arc<PlanEndpoint>, ledger: &Arc<FakeLedger>) -> Host {
    let clock = FakeGateway::new();
    Host {
        transport: Arc::clone(endpoint) as Arc<dyn HttpTransport>,
        ..with_ledger(clock.host(None), ledger)
    }
}

fn plan() -> opencode::PlanUsage {
    opencode::PlanUsage::new(PLAN_URL.to_owned(), Bearer::new("oc_sk_plan").unwrap())
}

#[test]
fn a_provider_with_a_plan_shows_its_limits_beside_the_local_record() {
    let endpoint = PlanEndpoint::answering(200, PLAN_BODY);
    let ledger = Arc::new(FakeLedger::default());
    record(&ledger, &completion("acme/model-1", 10, 5));
    let dashboard = Dashboard::new(plan_host(&endpoint, &ledger));

    dashboard.open_local_with_plan(&local_sign_in(), Some(plan()));
    dashboard.wait_for_fetch();
    let snap = dashboard.snapshot();

    assert_eq!(snap.scope, Some(Scope::Local));
    assert_eq!(snap.of(Period::Today).totals.request_count, 1);
    let limits = &snap.plan_limits.as_ref().expect("the plan's limits").value;
    let names: Vec<&str> = limits.iter().map(|limit| limit.name.as_str()).collect();
    assert_eq!(names, ["5h", "weekly", "monthly"]);
    assert!(limits[1].reached);
    assert_eq!(snap.plan_failure, None);
    assert_eq!(
        *endpoint.seen.lock().unwrap(),
        [(PLAN_URL.to_owned(), Some("Bearer oc_sk_plan".to_owned()))]
    );
}

#[test]
fn a_refused_plan_read_says_why_and_keeps_the_local_record() {
    let endpoint = PlanEndpoint::answering(403, r#"{"type":"error"}"#);
    let ledger = Arc::new(FakeLedger::default());
    record(&ledger, &completion("acme/model-1", 10, 5));
    let dashboard = Dashboard::new(plan_host(&endpoint, &ledger));

    dashboard.open_local_with_plan(&local_sign_in(), Some(plan()));
    dashboard.wait_for_fetch();
    let snap = dashboard.snapshot();

    assert_eq!(snap.status, Status::Ready);
    assert_eq!(snap.of(Period::Today).totals.request_count, 1);
    assert_eq!(snap.plan_limits, None);
    assert_eq!(snap.plan_failure, Some(Failure::Refused));
}

#[test]
fn a_provider_without_a_plan_never_asks_for_one() {
    let endpoint = PlanEndpoint::answering(200, PLAN_BODY);
    let ledger = Arc::new(FakeLedger::default());
    let dashboard = Dashboard::new(plan_host(&endpoint, &ledger));

    dashboard.open_local_with_plan(&local_sign_in(), None);
    dashboard.wait_for_fetch();

    assert_eq!(dashboard.snapshot().plan_limits, None);
    assert!(endpoint.seen.lock().unwrap().is_empty());
}

fn watched_plan(endpoint: &Arc<PlanEndpoint>) -> (Dashboard, Arc<FakeGateway>) {
    let clock = FakeGateway::new();
    let host = Host {
        transport: Arc::clone(endpoint) as Arc<dyn HttpTransport>,
        ..clock.host(None)
    };
    (Dashboard::new(host), clock)
}

#[test]
fn a_finished_turn_reads_the_plan_and_warns_once_about_a_reached_window() {
    let endpoint = PlanEndpoint::answering(200, PLAN_BODY);
    let (dashboard, clock) = watched_plan(&endpoint);

    assert!(dashboard.watch_plan_after_turn(Some(plan())));
    dashboard.wait_for_plan_watch();
    let warnings = dashboard.take_plan_warnings();
    let names: Vec<(&str, opencode::PlanWarningLevel)> = warnings
        .iter()
        .map(|warning| (warning.name.as_str(), warning.level))
        .collect();
    assert_eq!(names, [("weekly", opencode::PlanWarningLevel::Reached)]);
    assert_eq!(
        *endpoint.seen.lock().unwrap(),
        [(PLAN_URL.to_owned(), Some("Bearer oc_sk_plan".to_owned()))]
    );

    clock.advance(PLAN_WATCH_FLOOR_MS);
    assert!(dashboard.watch_plan_after_turn(Some(plan())));
    dashboard.wait_for_plan_watch();
    assert!(dashboard.take_plan_warnings().is_empty());
}

#[test]
fn turns_within_two_minutes_of_a_plan_read_do_not_read_it_again() {
    let endpoint = PlanEndpoint::answering(200, PLAN_BODY);
    let (dashboard, clock) = watched_plan(&endpoint);

    assert!(dashboard.watch_plan_after_turn(Some(plan())));
    dashboard.wait_for_plan_watch();
    clock.advance(PLAN_WATCH_FLOOR_MS - 1);
    assert!(!dashboard.watch_plan_after_turn(Some(plan())));
    assert_eq!(endpoint.seen.lock().unwrap().len(), 1);
}

#[test]
fn a_failed_plan_read_warns_about_nothing() {
    let endpoint = PlanEndpoint::answering(403, r#"{"type":"error"}"#);
    let (dashboard, _clock) = watched_plan(&endpoint);

    assert!(dashboard.watch_plan_after_turn(Some(plan())));
    dashboard.wait_for_plan_watch();
    assert!(dashboard.take_plan_warnings().is_empty());
}

#[test]
fn a_turn_on_a_provider_without_a_plan_reads_nothing() {
    let endpoint = PlanEndpoint::answering(200, PLAN_BODY);
    let (dashboard, _clock) = watched_plan(&endpoint);

    assert!(!dashboard.watch_plan_after_turn(None));
    dashboard.wait_for_plan_watch();
    assert!(dashboard.take_plan_warnings().is_empty());
    assert!(endpoint.seen.lock().unwrap().is_empty());
}

#[test]
fn the_last_plan_read_stays_for_the_status_line_after_its_warnings_are_taken() {
    let endpoint = PlanEndpoint::answering(200, PLAN_BODY);
    let (dashboard, _clock) = watched_plan(&endpoint);
    assert_eq!(dashboard.latest_plan_limits(), None);

    assert!(dashboard.watch_plan_after_turn(Some(plan())));
    dashboard.wait_for_plan_watch();
    assert!(!dashboard.take_plan_warnings().is_empty());
    let names: Vec<String> = dashboard
        .latest_plan_limits()
        .expect("the last read")
        .into_iter()
        .map(|limit| limit.name)
        .collect();
    assert_eq!(names, ["5h", "weekly", "monthly"]);

    dashboard.watch_plan_after_turn(None);
    assert_eq!(dashboard.latest_plan_limits(), None);
}
