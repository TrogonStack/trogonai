use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_host::http::{HttpError, HttpResponse, Redirects};
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedReply, ScriptedTransport};

use super::*;
use crate::direct_run::RunDeadline;

struct Recording {
    reply: Option<String>,
    clock: FixedClock,
    spent: Duration,
    seen: Arc<Mutex<Vec<VercelRequest>>>,
}

#[async_trait]
impl VercelTransport for Recording {
    async fn send(&self, request: &VercelRequest, _control: &DevboxControl) -> Result<Option<String>, DevboxError> {
        self.seen.lock().expect("no test panicked").push(request.clone());
        self.clock.advance(self.spent);
        Ok(self.reply.clone())
    }
}

struct Wired {
    sandbox: VercelSandbox<Recording>,
    seen: Arc<Mutex<Vec<VercelRequest>>>,
}

impl Wired {
    fn new(token: Option<VercelToken>, reply: Option<&str>, spent: Duration) -> Self {
        let clock = FixedClock::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let transport = Recording {
            reply: reply.map(str::to_owned),
            clock: clock.clone(),
            spent,
            seen: Arc::clone(&seen),
        };
        Self {
            sandbox: VercelSandbox::new(transport, token, Arc::new(clock)),
            seen,
        }
    }

    fn run(&self, control: &DevboxControl) -> Result<DevboxOutcome, DevboxError> {
        futures_executor::block_on(self.sandbox.execute("printf hi", "/work", control))
    }

    fn sent(&self) -> Vec<VercelRequest> {
        self.seen.lock().expect("no test panicked").clone()
    }
}

fn token() -> VercelToken {
    VercelToken::preferred(Some("oidc-token"), None).expect("a token was offered")
}

#[test]
fn the_token_a_machine_was_issued_wins_over_whatever_was_exported() {
    assert_eq!(
        VercelToken::preferred(Some("oidc"), Some("personal"))
            .expect("a token was offered")
            .as_str(),
        "oidc"
    );
    assert_eq!(
        VercelToken::preferred(None, Some("personal"))
            .expect("a token was offered")
            .as_str(),
        "personal"
    );
    assert_eq!(VercelToken::preferred(None, None), None);
    assert_eq!(token().authorization(), "Bearer oidc-token");
}

#[test]
fn the_command_crosses_as_a_shell_line_nobody_re_quoted() {
    let request = VercelRequest::new(&token(), "echo \"hi there\"", "/work");

    assert_eq!(request.endpoint(), super::ENDPOINT);
    assert_eq!(request.authorization(), "Bearer oidc-token");
    assert_eq!(
        request.body(),
        r#"{"command":"sh","args":["-lc","echo \"hi there\""],"cwd":"/work","wait":true}"#
    );
}

#[test]
fn a_reply_missing_any_part_of_a_finished_command_is_not_one() {
    let read = parse_response(r#"{"exitCode":3,"stdout":"ok","stderr":"","extra":1}"#, Some(7))
        .expect("everything a finished command says is there");
    assert_eq!(read.exit_code, 3);
    assert_eq!(read.stdout, "ok");
    assert_eq!(read.stderr, "");
    assert_eq!(read.duration_ms, Some(7));

    for unreadable in [
        "{}",
        r#"{"exitCode":0,"stdout":"ok"}"#,
        r#"{"exitCode":"0","stdout":"ok","stderr":""}"#,
        r#"{"exitCode":0,"stdout":1,"stderr":""}"#,
        "[]",
        "not json at all",
    ] {
        assert!(parse_response(unreadable, None).is_err(), "{unreadable}");
    }
}

#[test]
fn a_sandbox_nobody_has_a_credential_for_is_never_asked() {
    let wired = Wired::new(None, Some("{}"), Duration::ZERO);

    assert_eq!(
        wired.run(&DevboxControl::uninterruptible()),
        Ok(DevboxOutcome::NotThere)
    );
    assert!(wired.sent().is_empty());
}

#[test]
fn an_unreadable_reply_never_claims_the_command_was_not_delivered() {
    for reply in [None, Some("{}"), Some("<html>gateway timeout</html>")] {
        let wired = Wired::new(Some(token()), reply, Duration::ZERO);
        assert_eq!(
            wired.run(&DevboxControl::uninterruptible()),
            Err(DevboxError::DeliveryUnknown)
        );
    }
}

#[test]
fn a_run_that_was_already_stopped_never_reaches_the_wire() {
    let flag = CancelToken::new();
    flag.cancel();
    let wired = Wired::new(Some(token()), Some("{}"), Duration::ZERO);
    let cancelled = DevboxControl::uninterruptible().with_cancellation(flag);
    assert_eq!(wired.run(&cancelled), Err(DevboxError::Cancelled));

    let expired = DevboxControl::uninterruptible().with_deadline(RunDeadline::new(0, 0));
    assert_eq!(wired.run(&expired), Err(DevboxError::TimedOut));

    assert!(wired.sent().is_empty());
}

#[test]
fn how_long_the_sandbox_took_is_measured_around_the_wire() {
    let wired = Wired::new(
        Some(token()),
        Some(r#"{"exitCode":0,"stdout":"hi\n","stderr":""}"#),
        Duration::from_millis(250),
    );

    let outcome = wired
        .run(&DevboxControl::uninterruptible())
        .expect("nothing stopped the run");

    let DevboxOutcome::Ran(result) = outcome else {
        panic!("the sandbox ran the command");
    };
    assert_eq!(result.stdout, "hi\n");
    assert_eq!(result.duration_ms, Some(250));
    assert_eq!(wired.sent().len(), 1);
}

#[test]
fn a_clock_that_read_backwards_reports_no_time_at_all() {
    assert_eq!(elapsed_ms(Duration::from_millis(10), Duration::from_millis(40)), 30);
    assert_eq!(elapsed_ms(Duration::from_millis(40), Duration::from_millis(10)), 0);
}

/// A host that never answers, so the race is decided by everything else.
struct Stalled;

/// A scripted host two owners can hold, so a test can read what was sent.
struct Shared(Arc<ScriptedTransport>);

#[async_trait]
impl HttpTransport for Shared {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.0.send(request).await
    }
}

#[async_trait]
impl HttpTransport for Stalled {
    async fn send(&self, _request: HttpRequest) -> Result<HttpResponse, HttpError> {
        pending().await
    }
}

fn over<Http>(http: Http) -> HttpVercelTransport<Http> {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    HttpVercelTransport::new(http, Arc::new(clock), Arc::new(timer))
}

fn a_request() -> VercelRequest {
    VercelRequest::new(
        &VercelToken::preferred(Some("tok"), None).expect("a token was offered"),
        "ls",
        "/srv",
    )
}

#[test]
fn a_request_carries_the_credential_and_asks_for_the_redirect_rather_than_following_it() {
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(
        "{\"exitCode\":0,\"stdout\":\"out\",\"stderr\":\"\"}",
    )));
    let transport = over(Shared(Arc::clone(&http)));

    let reply =
        block_on(transport.send(&a_request(), &DevboxControl::uninterruptible())).expect("nothing stopped the run");

    assert_eq!(
        reply.as_deref(),
        Some("{\"exitCode\":0,\"stdout\":\"out\",\"stderr\":\"\"}")
    );
    let sent = http.sent();
    assert_eq!(sent[0].url, super::ENDPOINT);
    assert_eq!(
        sent[0].headers.get("authorization").map(String::as_str),
        Some("Bearer tok")
    );
    assert_eq!(
        sent[0].headers.get("content-type").map(String::as_str),
        Some("application/json")
    );
    assert_eq!(sent[0].redirects, Redirects::Returned);
}

#[test]
fn a_status_the_sandbox_did_not_promise_reads_as_a_request_that_did_not_get_through() {
    let transport = over(ScriptedTransport::new().answering(ScriptedReply::new(500)));

    let reply = block_on(transport.send(&a_request(), &DevboxControl::uninterruptible()))
        .expect("a refused request is not a stopped run");

    assert_eq!(reply, None);
}

#[test]
fn a_host_that_cannot_reach_the_sandbox_says_so_the_same_way() {
    let transport = over(ScriptedTransport::new().refusing(HttpError::Transport {
        message: "connection refused".to_owned(),
        possibly_delivered: false,
    }));

    let reply = block_on(transport.send(&a_request(), &DevboxControl::uninterruptible()))
        .expect("an unreachable sandbox is not a stopped run");

    assert_eq!(reply, None);
}

#[test]
fn a_sandbox_that_never_answers_costs_the_ceiling_and_no_more() {
    let transport = over(Stalled);

    let reply = block_on(transport.send(&a_request(), &DevboxControl::uninterruptible()))
        .expect("running out of rope is not a stopped run");

    assert_eq!(reply, None);
}

#[test]
fn a_person_who_asked_for_a_stop_gets_one_even_while_the_sandbox_is_still_thinking() {
    let flag = CancelToken::new();
    flag.cancel();
    let control = DevboxControl::uninterruptible().with_cancellation(flag);
    let transport = over(Stalled);

    let stopped = block_on(transport.send(&a_request(), &control));

    assert_eq!(stopped, Err(DevboxError::Cancelled));
}

#[test]
fn a_run_whose_window_closed_is_stopped_rather_than_told_the_request_failed() {
    let control = DevboxControl::uninterruptible().with_deadline(RunDeadline::new(0, 0));
    let transport = over(Stalled);

    let stopped = block_on(transport.send(&a_request(), &control));

    assert_eq!(stopped, Err(DevboxError::TimedOut));
}
