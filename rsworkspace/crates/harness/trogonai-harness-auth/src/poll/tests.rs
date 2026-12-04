use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, RecordingUrlOpener};
use trogonai_harness_host::{LaunchOutcome, NoUrlOpener};
use trogonai_harness_types::Credential;

use super::*;
use crate::secret::SecretBytes;
use crate::transport::{Request, Response, TransportError};

const GRANT: &str = r#"{"token_type":"Bearer","access_token":"at_1","expires_in":3600,"scope":"openid"}"#;
const PENDING: &str = r#"{"error":"authorization_pending"}"#;
const SLOW_DOWN: &str = r#"{"error":"slow_down"}"#;
const DENIED: &str = r#"{"error":"access_denied"}"#;

#[derive(Debug)]
struct ScriptedTransport {
    answers: Mutex<Vec<&'static str>>,
    sent: Mutex<usize>,
}

impl ScriptedTransport {
    fn answering(answers: &[&'static str]) -> Self {
        let mut queued = answers.to_vec();
        queued.reverse();
        Self {
            answers: Mutex::new(queued),
            sent: Mutex::new(0),
        }
    }

    fn sent(&self) -> usize {
        *self.sent.lock().expect("transport poisoned")
    }
}

#[async_trait]
impl OAuthTransport for ScriptedTransport {
    async fn execute(&self, _request: Request<'_>) -> Result<Response, TransportError> {
        *self.sent.lock().expect("transport poisoned") += 1;
        let body = self
            .answers
            .lock()
            .expect("transport poisoned")
            .pop()
            .expect("the poll asked more times than the test scripted");
        let body = SecretBytes::from_text(body);
        if body.expose_text().contains("\"error\"") {
            Ok(Response::rejected(body))
        } else {
            Ok(Response::accepted(body))
        }
    }
}

#[derive(Debug, Default)]
struct NobodyAsks;

#[async_trait]
impl BrowserRequest for NobodyAsks {
    async fn asked_within(&self, _slice: Duration) -> bool {
        false
    }
}

#[derive(Debug)]
struct AsksOnce {
    asked: Mutex<bool>,
}

impl AsksOnce {
    fn new() -> Self {
        Self {
            asked: Mutex::new(false),
        }
    }
}

#[async_trait]
impl BrowserRequest for AsksOnce {
    async fn asked_within(&self, _slice: Duration) -> bool {
        let mut asked = self.asked.lock().expect("prompt poisoned");
        if *asked {
            return false;
        }
        *asked = true;
        true
    }
}

fn metadata() -> Metadata {
    Metadata {
        issuer: "https://issuer.test".to_owned(),
        device_authorization_endpoint: "https://issuer.test/device".to_owned(),
        token_endpoint: "https://issuer.test/token".to_owned(),
        revocation_endpoint: None,
    }
}

fn device(expires_in_seconds: i64, interval_seconds: i64) -> DeviceAuthorization {
    DeviceAuthorization {
        device_code: Credential::new("dc_1").expect("a device code"),
        user_code: "ABCD-1234".to_owned(),
        verification_uri: "https://vercel.test/device".to_owned(),
        verification_uri_complete: None,
        expires_in_seconds,
        interval_seconds,
    }
}

#[test]
fn an_issuer_that_asks_for_no_interval_is_polled_once_a_second() {
    assert_eq!(poll_interval(0), Ok(Duration::from_secs(1)));
    assert_eq!(poll_interval(-5), Ok(Duration::from_secs(1)));
    assert_eq!(poll_interval(5), Ok(Duration::from_secs(5)));
}

#[test]
fn an_interval_nobody_could_wait_out_is_not_an_interval() {
    assert_eq!(poll_interval(i64::MAX), Err(OAuthError::InvalidResponse));
    assert_eq!(poll_interval(i64::MAX / 1_000), Err(OAuthError::InvalidResponse));
}

#[test]
fn a_schedule_starts_due_immediately_and_ends_when_the_code_does() {
    let schedule = PollSchedule::starting(UnixMillis::new(1_000), &device(600, 5)).expect("a schedule");

    assert!(!schedule.is_too_soon(UnixMillis::new(1_000)));
    assert_eq!(schedule.wait_from(UnixMillis::new(1_000)), Duration::ZERO);
    assert!(!schedule.has_expired(UnixMillis::new(600_999)));
    assert!(schedule.has_expired(UnixMillis::new(601_000)));
}

#[test]
fn the_next_poll_is_one_interval_after_the_last_answer() {
    let mut schedule = PollSchedule::starting(UnixMillis::new(0), &device(600, 5)).expect("a schedule");
    schedule
        .schedule_next(UnixMillis::new(1_200))
        .expect("a moment that exists");

    assert!(schedule.is_too_soon(UnixMillis::new(6_199)));
    assert_eq!(schedule.wait_from(UnixMillis::new(1_200)), Duration::from_secs(5));
    assert!(!schedule.is_too_soon(UnixMillis::new(6_200)));
}

#[test]
fn an_issuer_asking_for_a_slower_poll_is_waited_out_five_seconds_longer() {
    let mut schedule = PollSchedule::starting(UnixMillis::new(0), &device(600, 5)).expect("a schedule");
    schedule.slow_down().expect("a longer interval");
    schedule
        .schedule_next(UnixMillis::new(0))
        .expect("a moment that exists");

    assert_eq!(schedule.wait_from(UnixMillis::new(0)), Duration::from_secs(10));
}

#[test]
fn a_slow_down_past_what_can_be_waited_out_is_refused() {
    let longest = i64::try_from(MAX_POLL_INTERVAL_MS / 1_000).expect("a number of seconds");
    let mut schedule = PollSchedule::starting(UnixMillis::new(0), &device(600, longest)).expect("a schedule");

    assert_eq!(schedule.slow_down(), Err(OAuthError::InvalidResponse));
}

#[test]
fn a_sign_in_the_person_finished_hands_back_the_grant() {
    let transport = ScriptedTransport::answering(&[PENDING, GRANT]);
    let metadata = metadata();
    let device = device(600, 1);
    let poll = DevicePoll::of(&transport, &metadata, "cid", &device);
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let mut prompt = BrowserPrompt::new("https://vercel.test/device", false);
    let seams = PollSeams {
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
        browser: &NobodyAsks,
        opener: &NoUrlOpener,
    };

    let token = block_on(poll_for_token(&poll, &mut prompt, &seams)).expect("a grant");

    assert_eq!(token.access_token.expose(), "at_1");
    assert_eq!(transport.sent(), 2);
}

#[test]
fn a_device_code_that_ran_out_ends_the_wait_rather_than_the_polling() {
    let transport = ScriptedTransport::answering(&[PENDING]);
    let metadata = metadata();
    let device = device(1, 5);
    let poll = DevicePoll::of(&transport, &metadata, "cid", &device);
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let mut prompt = BrowserPrompt::new("https://vercel.test/device", false);
    let seams = PollSeams {
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
        browser: &NobodyAsks,
        opener: &NoUrlOpener,
    };

    assert_eq!(
        block_on(poll_for_token(&poll, &mut prompt, &seams)),
        Err(PollError::TimedOut)
    );
    assert_eq!(transport.sent(), 1);
}

#[test]
fn an_issuer_refusing_outright_stops_the_poll_rather_than_repeating_it() {
    let transport = ScriptedTransport::answering(&[DENIED]);
    let metadata = metadata();
    let device = device(600, 1);
    let poll = DevicePoll::of(&transport, &metadata, "cid", &device);
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let mut prompt = BrowserPrompt::new("https://vercel.test/device", false);
    let seams = PollSeams {
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
        browser: &NobodyAsks,
        opener: &NoUrlOpener,
    };

    assert_eq!(
        block_on(poll_for_token(&poll, &mut prompt, &seams)),
        Err(PollError::OAuth(OAuthError::AccessDenied))
    );
}

#[test]
fn a_slow_down_lengthens_the_wait_before_the_next_question() {
    let transport = ScriptedTransport::answering(&[SLOW_DOWN, GRANT]);
    let metadata = metadata();
    let device = device(600, 1);
    let poll = DevicePoll::of(&transport, &metadata, "cid", &device);
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let mut prompt = BrowserPrompt::new("https://vercel.test/device", false);
    let seams = PollSeams {
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
        browser: &NobodyAsks,
        opener: &NoUrlOpener,
    };

    block_on(poll_for_token(&poll, &mut prompt, &seams)).expect("a grant");

    assert_eq!(clock.elapsed(), Duration::from_secs(6));
}

#[test]
fn a_grant_that_arrives_after_somebody_said_stop_is_not_a_sign_in() {
    let metadata = metadata();
    let device = device(600, 1);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    let transport = CancellingTransport {
        inner: ScriptedTransport::answering(&[GRANT]),
        cancel: cancel.clone(),
    };
    let poll = DevicePoll::of(&transport, &metadata, "cid", &device);
    let mut schedule = PollSchedule::starting(now_on(&clock), &device).expect("a schedule");

    assert_eq!(
        block_on(poll_token_step(&poll, &clock, &cancel, &mut schedule)).unwrap_err(),
        PollError::Cancelled
    );
    assert_eq!(transport.inner.sent(), 1);
}

#[derive(Debug)]
struct CancellingTransport {
    inner: ScriptedTransport,
    cancel: CancelToken,
}

#[async_trait]
impl OAuthTransport for CancellingTransport {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        let response = self.inner.execute(request).await;
        self.cancel.cancel();
        response
    }
}

#[test]
fn a_sign_in_somebody_stopped_is_not_asked_about_again() {
    let transport = ScriptedTransport::answering(&[]);
    let metadata = metadata();
    let device = device(600, 1);
    let poll = DevicePoll::of(&transport, &metadata, "cid", &device);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    cancel.cancel();
    let mut schedule = PollSchedule::starting(now_on(&clock), &device).expect("a schedule");

    assert_eq!(
        block_on(poll_token_step(&poll, &clock, &cancel, &mut schedule)).unwrap_err(),
        PollError::Cancelled
    );
    assert_eq!(transport.sent(), 0);
}

#[test]
fn pressing_enter_during_the_wait_opens_the_page_once() {
    let transport = ScriptedTransport::answering(&[PENDING, GRANT]);
    let metadata = metadata();
    let device = device(600, 1);
    let poll = DevicePoll::of(&transport, &metadata, "cid", &device);
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let opener = RecordingUrlOpener::new(LaunchOutcome::Opened);
    let mut prompt = BrowserPrompt::new("https://vercel.test/device", true);
    let seams = PollSeams {
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
        browser: &AsksOnce::new(),
        opener: &opener,
    };

    block_on(poll_for_token(&poll, &mut prompt, &seams)).expect("a grant");

    assert_eq!(opener.asked(), vec!["https://vercel.test/device".to_owned()]);
    assert!(!prompt.awaits_a_request());
}

#[test]
fn a_person_is_only_offered_the_browser_where_pressing_enter_could_work() {
    assert!(browser_open_is_offered(false, true, true));
    assert!(!browser_open_is_offered(true, true, true));
    assert!(!browser_open_is_offered(false, false, true));
    assert!(!browser_open_is_offered(false, true, false));
}

#[test]
fn what_a_person_is_told_says_whether_pressing_enter_does_anything() {
    assert_eq!(
        BrowserPrompt::new("https://vercel.test/device", true).waiting_message(),
        WAITING_MESSAGE_WITH_BROWSER
    );
    assert_eq!(
        BrowserPrompt::new("https://vercel.test/device", false).waiting_message(),
        WAITING_MESSAGE
    );
}
