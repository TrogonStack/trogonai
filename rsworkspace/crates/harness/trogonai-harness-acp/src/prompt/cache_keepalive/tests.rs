use std::sync::Mutex;
use std::time::{Instant, SystemTime};

use trogonai_harness_contracts::provider::{EventStream, ProviderError, RequestOptions};
use trogonai_harness_types::{Message, ModelId, ProviderCompletion};

use super::*;

/// A provider that answers every re-send from the cache, or not.
struct Model {
    cache_read: Option<u64>,
    fail: bool,
    /// A clock each re-send moves forward, and by how much.
    advances: Option<(Arc<Manual>, Duration)>,
    requests: Mutex<Vec<ProviderRequest>>,
}

impl Model {
    fn new(cache_read: Option<u64>, fail: bool) -> Arc<Self> {
        Arc::new(Self {
            cache_read,
            fail,
            advances: None,
            requests: Mutex::default(),
        })
    }

    /// A model that hits the cache, and whose every re-send moves `clock` on
    /// by `step`, as if the keep-alive had waited that long for the next one.
    fn advancing(clock: Arc<Manual>, step: Duration) -> Arc<Self> {
        Arc::new(Self {
            cache_read: Some(9_000),
            fail: false,
            advances: Some((clock, step)),
            requests: Mutex::default(),
        })
    }

    fn requests(&self) -> Vec<ProviderRequest> {
        self.requests.lock().expect("requests").clone()
    }
}

#[async_trait::async_trait]
impl StreamProvider for Model {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().expect("requests").push(request);
        if let Some((clock, step)) = &self.advances {
            clock.advance(*step);
        }
        if self.fail {
            return Err(ProviderError::Cancelled);
        }
        let usage = ProviderUsage {
            input_tokens: Some(10_000),
            output_tokens: Some(1),
            cache_read_tokens: self.cache_read,
            ..ProviderUsage::default()
        };
        let finished = StreamEvent::Finished(Box::new(ProviderCompletion {
            usage,
            ..ProviderCompletion::default()
        }));
        Ok(Box::pin(futures_util::stream::iter([Ok(finished)])))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn turn_request() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("claude-opus-5-5").expect("model"),
        messages: vec![
            Message::system("be careful"),
            Message::user("fix the parser"),
            Message::assistant(Some("fixed".to_owned()), Vec::new()),
        ],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: trogonai_harness_contracts::provider::ToolChoice::Auto,
        options: RequestOptions {
            max_output_tokens: Some(64_000),
            ..RequestOptions::default()
        },
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    }
}

const fn schedule(lifetime_ms: u64, lead_ms: u64, max_idle_ms: u64) -> Schedule {
    Schedule {
        lifetime: Duration::from_millis(lifetime_ms),
        lead: Duration::from_millis(lead_ms),
        max_idle: Duration::from_millis(max_idle_ms),
        deadline: Duration::from_secs(5),
    }
}

/// The host's monotonic clock, started a second before the test.
struct Monotonic(Instant);

impl Clock for Monotonic {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }
}

/// A clock that only moves when told to, so no read depends on when a thread
/// happens to run.
struct Manual(Mutex<Duration>);

impl Manual {
    fn at(elapsed: Duration) -> Arc<Self> {
        Arc::new(Self(Mutex::new(elapsed)))
    }

    fn advance(&self, by: Duration) {
        *self.0.lock().expect("manual clock") += by;
    }
}

impl Clock for Manual {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + self.elapsed()
    }

    fn elapsed(&self) -> Duration {
        *self.0.lock().expect("manual clock")
    }
}

/// Waits for the keep-alive worker to end, which drops its handle on `model`.
fn wait_for_the_worker_to_end(model: &Arc<Model>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Arc::strong_count(model) > 1 {
        assert!(Instant::now() < deadline, "the keep-alive worker never ended");
        thread::sleep(Duration::from_millis(5));
    }
}

fn clock() -> Arc<dyn Clock> {
    Arc::new(Monotonic(
        Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("the clock runs past one second"),
    ))
}

/// Starts `keepalive` for a turn whose last request was sent `ago` before now.
fn start_sent(keepalive: &CacheKeepAlive, model: &Arc<Model>, ago: Duration, schedule: Schedule) {
    let clock = clock();
    let sent_at = clock.elapsed().saturating_sub(ago);
    keepalive.start(model.clone(), turn_request(), sent_at, schedule, clock);
}

/// Waits long enough for every re-send the schedule allows to have happened.
fn settle_for(duration_ms: u64) {
    thread::sleep(Duration::from_millis(duration_ms));
}

#[test]
fn the_last_request_is_resent_for_one_token_before_expiry_until_the_idle_limit() {
    let start = Duration::from_secs(1);
    let clock = Manual::at(start);
    // Each re-send is due 20 ms after the last one started, and moves the
    // clock to when the next one is due, so the worker never waits on the host.
    let model = Model::advancing(Arc::clone(&clock), Duration::from_millis(20));
    let keepalive = CacheKeepAlive::default();
    // The turn's last request started 20 ms ago, so its first re-send is due now.
    let sent_at = start - Duration::from_millis(20);
    keepalive.start(
        model.clone(),
        turn_request(),
        sent_at,
        schedule(40, 20, 100),
        Arc::clone(&clock) as Arc<dyn Clock>,
    );
    wait_for_the_worker_to_end(&model);

    let requests = model.requests();
    // Due at 0, 20, 40, 60 and 80 ms after the turn ended; the one due at
    // 100 ms is at the idle limit and is not sent.
    assert_eq!(requests.len(), 5);
    assert_eq!(clock.elapsed(), start + Duration::from_millis(100));
    for request in &requests {
        assert_eq!(request.messages, turn_request().messages);
        assert_eq!(request.options.max_output_tokens, Some(1));
        assert_eq!(request.options.deadline, Some(Duration::from_secs(5)));
    }
    let usage = keepalive.take_usage();
    assert_eq!(usage.len(), requests.len());
    assert!(keepalive.take_usage().is_empty(), "each re-send is counted once");
}

#[test]
fn a_stopped_keepalive_sends_nothing() {
    let model = Model::new(Some(9_000), false);
    let keepalive = CacheKeepAlive::default();
    start_sent(&keepalive, &model, Duration::ZERO, schedule(150, 0, 10_000));
    keepalive.stop();
    settle_for(400);

    assert!(model.requests().is_empty());
}

#[test]
fn dropping_the_session_stops_the_keepalive() {
    let model = Model::new(Some(9_000), false);
    let keepalive = CacheKeepAlive::default();
    start_sent(&keepalive, &model, Duration::ZERO, schedule(150, 0, 10_000));
    drop(keepalive);
    settle_for(400);

    assert!(model.requests().is_empty());
}

#[test]
fn a_resend_that_misses_the_cache_is_the_last() {
    let model = Model::new(Some(0), false);
    let keepalive = CacheKeepAlive::default();
    start_sent(&keepalive, &model, Duration::ZERO, schedule(20, 10, 10_000));
    settle_for(300);

    assert_eq!(model.requests().len(), 1);
    assert_eq!(keepalive.take_usage().len(), 1, "the miss still cost something");
}

#[test]
fn a_failed_resend_is_the_last() {
    let model = Model::new(Some(9_000), true);
    let keepalive = CacheKeepAlive::default();
    start_sent(&keepalive, &model, Duration::ZERO, schedule(20, 10, 10_000));
    settle_for(300);

    assert_eq!(model.requests().len(), 1);
    assert!(keepalive.take_usage().is_empty());
}

#[test]
fn a_turn_sent_long_ago_is_resent_at_once() {
    let model = Model::new(Some(9_000), false);
    let keepalive = CacheKeepAlive::default();
    // The turn's last request started 50 ms ago, so its entry is due now.
    start_sent(&keepalive, &model, Duration::from_millis(50), schedule(60, 10, 30));
    settle_for(300);

    assert_eq!(model.requests().len(), 1);
}

#[test]
fn only_a_configured_anthropic_provider_on_the_five_minute_cache_is_kept_warm() {
    let registry = trogonai_harness_config::configured_provider::Registry::parse_json(
        r#"{
            "five":{"protocol":"anthropic-messages","base_url":"https://api.anthropic.com/v1","auth":{"type":"x-api-key","env":"KEY"}},
            "hour":{"protocol":"anthropic-messages","base_url":"https://api.anthropic.com/v1","auth":{"type":"x-api-key","env":"KEY"},"cache_ttl":"1h"},
            "chat":{"protocol":"openai-chat-completions","base_url":"https://example.com/v1","auth":{"type":"bearer","env":"KEY"}}
        }"#,
    )
    .expect("registry");
    let kept = |name: &str| keeps_a_five_minute_cache(&registry, ProviderId::parse(name).expect("provider"));

    assert!(kept("five"));
    assert!(!kept("hour"));
    assert!(!kept("chat"));
    assert!(!kept("missing"));
    assert!(!kept("gateway"));
}
