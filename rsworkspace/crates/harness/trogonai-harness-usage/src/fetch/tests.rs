use bytes::Bytes;
use futures_executor::block_on;
use trogonai_harness_host::Redirects;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedReply, ScriptedTransport};

use super::*;

struct Harness {
    transport: ScriptedTransport,
    timer: FixedTimer,
    cancel: CancelToken,
    origins: Origins,
}

impl Harness {
    fn new(replies: Vec<Result<ScriptedReply, HttpError>>) -> Self {
        let transport = replies
            .into_iter()
            .fold(ScriptedTransport::new(), |t, reply| match reply {
                Ok(reply) => t.answering(reply),
                Err(error) => t.refusing(error),
            });
        Self {
            transport,
            timer: FixedTimer::on(FixedClock::new()),
            cancel: CancelToken::new(),
            origins: Origins::production(),
        }
    }

    fn get(&self, request: Request<'_>) -> Result<Vec<u8>, Stop> {
        block_on(get(
            Reach {
                transport: &self.transport,
                timer: &self.timer,
                cancel: &self.cancel,
                origins: &self.origins,
            },
            request,
        ))
    }
}

fn path(text: &str) -> RequestPath {
    RequestPath::new(text.to_owned())
}

fn bearer() -> Bearer {
    Bearer::new("vca_token").unwrap()
}

#[test]
fn each_service_gets_its_account_headers_and_no_redirects() {
    let origins = Origins::production();
    let report = path("/v1/report?x=1");
    let token = bearer();
    let gateway = Request {
        service: Service::Gateway,
        path: &report,
        bearer: &token,
        team: Some("r-team"),
        account_id: None,
    }
    .http(&origins);
    assert_eq!(gateway.url, "https://ai-gateway.vercel.sh/v1/report?x=1");
    assert_eq!(gateway.redirects, Redirects::Returned);
    assert_eq!(gateway.headers["authorization"], "Bearer vca_token");
    assert_eq!(gateway.headers["x-vercel-ai-gateway-team"], "r-team");
    assert_eq!(gateway.headers["user-agent"], USER_AGENT);
    assert!(!gateway.headers.contains_key("chatgpt-account-id"));

    let chatgpt = Request {
        service: Service::Chatgpt,
        path: &report,
        bearer: &token,
        team: None,
        account_id: Some("r-acct"),
    }
    .http(&origins);
    assert!(chatgpt.url.starts_with("https://chatgpt.com/"));
    assert_eq!(chatgpt.headers["chatgpt-account-id"], "r-acct");
    assert_eq!(chatgpt.headers["originator"], "trogonai");
    assert!(!chatgpt.headers.contains_key("x-vercel-ai-gateway-team"));

    let grok = Request {
        service: Service::Grok,
        path: &report,
        bearer: &token,
        team: None,
        account_id: Some("s-acct"),
    }
    .http(&origins);
    assert!(grok.url.starts_with("https://cli-chat-proxy.grok.com/v1/"));
    assert_eq!(grok.headers["X-XAI-Token-Auth"], "xai-grok-cli");
    assert_eq!(grok.headers["x-userid"], "s-acct");
    assert_eq!(grok.headers["x-grok-client-identifier"], "trogonai");

    let budget = Request {
        service: Service::VercelApi,
        path: &report,
        bearer: &token,
        team: None,
        account_id: Some("ignored"),
    }
    .http(&origins);
    assert!(budget.url.starts_with("https://api.vercel.com/"));
    assert!(!budget.headers.contains_key("x-userid"));
}

#[test]
fn only_loopback_overrides_move_a_service() {
    let moved = Origins::resolve(
        GatewayEndpoint::production(),
        Some("http://127.0.0.1:4010/"),
        Some("http://localhost:4011"),
        Some("https://evil.example"),
    );
    assert_eq!(moved.of(Service::VercelApi), "http://127.0.0.1:4010");
    assert_eq!(moved.of(Service::Chatgpt), "http://localhost:4011");
    assert_eq!(moved.of(Service::Grok), GROK_ORIGIN);
    assert_eq!(moved.of(Service::Gateway), "https://ai-gateway.vercel.sh");
}

#[test]
fn statuses_map_to_what_a_person_can_act_on() {
    assert_eq!(Failure::of_status(401), Failure::Refused);
    assert_eq!(Failure::of_status(403), Failure::Refused);
    assert_eq!(Failure::of_status(402), Failure::NotAvailable);
    assert_eq!(Failure::of_status(404), Failure::NotAvailable);
    assert_eq!(Failure::of_status(429), Failure::RateLimited);
    assert_eq!(Failure::of_status(503), Failure::Server);
    assert_eq!(Failure::of_status(302), Failure::BadResponse);
    assert_eq!(Failure::of_status(418), Failure::BadResponse);
}

fn report_request<'a>(report: &'a RequestPath, token: &'a Bearer) -> Request<'a> {
    Request {
        service: Service::Gateway,
        path: report,
        bearer: token,
        team: None,
        account_id: None,
    }
}

#[test]
fn a_body_over_one_mebibyte_is_refused_and_one_at_the_cap_is_read() {
    let report = path("/v1/report");
    let token = bearer();
    let at_cap = vec![b' '; MAX_BODY_BYTES];
    let harness = Harness::new(vec![
        Ok(ScriptedReply::new(200).chunks([
            Bytes::from(at_cap[..MAX_BODY_BYTES / 2].to_vec()),
            Bytes::from(at_cap[MAX_BODY_BYTES / 2..].to_vec()),
        ])),
        Ok(ScriptedReply::new(200).chunks([Bytes::from(at_cap.clone()), Bytes::from_static(b" ")])),
    ]);
    assert_eq!(
        harness.get(report_request(&report, &token)).unwrap().len(),
        MAX_BODY_BYTES
    );
    assert_eq!(
        harness.get(report_request(&report, &token)),
        Err(Stop::Failed(Failure::BadResponse))
    );
}

#[test]
fn a_request_that_outlives_its_window_is_a_network_failure() {
    let report = path("/v1/report");
    let token = bearer();
    let harness = Harness::new(vec![Ok(ScriptedReply::new(200).pending_body())]);
    assert_eq!(
        harness.get(report_request(&report, &token)),
        Err(Stop::Failed(Failure::Network))
    );
}

#[test]
fn transport_errors_cancellation_and_statuses_stop_the_fetch() {
    let report = path("/v1/report");
    let token = bearer();
    let harness = Harness::new(vec![
        Err(HttpError::Transport {
            message: "reset".to_owned(),
            possibly_delivered: false,
        }),
        Ok(ScriptedReply::new(429).body(b"{}")),
    ]);
    assert_eq!(
        harness.get(report_request(&report, &token)),
        Err(Stop::Failed(Failure::Network))
    );
    assert_eq!(
        harness.get(report_request(&report, &token)),
        Err(Stop::Failed(Failure::RateLimited))
    );
    harness.cancel.cancel();
    assert_eq!(harness.get(report_request(&report, &token)), Err(Stop::Cancelled));
}
