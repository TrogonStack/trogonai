use super::{SlackApiError, SlackOutbound, escape};
use crate::parse::SlackTarget;
use crate::slack_channel_id::SlackChannelId;
use crate::slack_ts::SlackTs;
use channel_acp_port::{BotToken, EditText, SendText};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn outbound(server: &MockServer) -> SlackOutbound {
    SlackOutbound::new(
        reqwest::Client::new(),
        BotToken::new("xoxb-secret").expect("token"),
        server.uri(),
    )
}

fn thread() -> SlackTarget {
    SlackTarget {
        channel: SlackChannelId::new("C0CHAN").expect("channel"),
        thread: Some(SlackTs::new("1700000000.000100").expect("ts")),
    }
}

/// A reply is posted in the thread, as the bot, with its text escaped; the ts
/// Slack gives back is what a later edit names.
#[tokio::test]
async fn a_reply_is_posted_in_its_thread_and_edited_by_the_ts_slack_returned() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat.postMessage"))
        .and(header("authorization", "Bearer xoxb-secret"))
        .and(body_json(serde_json::json!({
            "channel": "C0CHAN", "thread_ts": "1700000000.000100", "text": "hi &lt;!channel&gt;",
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true, "channel": "C0CHAN", "ts": "1700000000.000900",
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat.update"))
        .and(body_json(serde_json::json!({
            "channel": "C0CHAN", "ts": "1700000000.000900", "text": "hi there",
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true, "channel": "C0CHAN", "ts": "1700000000.000900",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let slack = outbound(&server);

    let sent = slack.send_text(thread(), "hi <!channel>").await.expect("posted");
    assert_eq!(sent.ts, SlackTs::new("1700000000.000900").expect("ts"));
    slack.edit_text(thread(), &sent, "hi there").await.expect("edited");
}

/// Slack answers a refusal with HTTP 200 and `ok: false`; it must surface as
/// a failure that names the method and Slack's reason, not as a sent message.
#[tokio::test]
async fn a_refusal_names_the_method_and_slacks_reason() {
    let server = MockServer::start().await;
    Mock::given(path("/chat.postMessage"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "ok": false, "error": "not_in_channel" })),
        )
        .mount(&server)
        .await;

    let error = outbound(&server).send_text(thread(), "hi").await.expect_err("refused");
    assert!(
        matches!(&error, SlackApiError::Refused { method: "chat.postMessage", error } if error == "not_in_channel"),
        "{error:?}"
    );
}

/// A rate-limited call waits as long as Slack asks and is tried once more.
#[tokio::test]
async fn a_rate_limited_call_is_retried_after_the_wait_slack_asks_for() {
    let server = MockServer::start().await;
    Mock::given(path("/chat.postMessage"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "2"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(path("/chat.postMessage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true, "channel": "C0CHAN", "ts": "1700000000.000900",
        })))
        .mount(&server)
        .await;

    let started = std::time::Instant::now();
    outbound(&server)
        .send_text(thread(), "hi")
        .await
        .expect("posted on retry");
    // Longer than the channel's own one-second spacing, so only the pause
    // Slack asked for can account for it.
    assert!(started.elapsed() >= std::time::Duration::from_secs(2));
}

#[tokio::test]
async fn the_bot_is_identified_by_auth_test() {
    let server = MockServer::start().await;
    Mock::given(path("/auth.test"))
        .and(header("authorization", "Bearer xoxb-secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true, "user_id": "UBOT", "bot_id": "B1", "team": "Acme",
        })))
        .mount(&server)
        .await;
    assert_eq!(outbound(&server).bot_user().await.expect("identified").as_str(), "UBOT");
}

#[test]
fn slack_formatting_characters_are_escaped() {
    assert_eq!(escape("a & b <@U1> <!here>"), "a &amp; b &lt;@U1&gt; &lt;!here&gt;");
}

/// An `ok` answer that lacks what Slack documents is its own failure, not a
/// refusal with no reason.
#[tokio::test]
async fn an_answer_missing_its_fields_is_not_mistaken_for_a_refusal() {
    let server = MockServer::start().await;
    Mock::given(path("/chat.postMessage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "ok": true })))
        .mount(&server)
        .await;

    let error = outbound(&server).send_text(thread(), "hi").await.expect_err("no ts");
    assert!(
        matches!(
            error,
            SlackApiError::Body {
                method: "chat.postMessage",
                ..
            }
        ),
        "{error:?}"
    );
}

/// A reply at the top of a DM has no thread, and leaves `thread_ts` out rather
/// than sending it null, which Slack refuses as `invalid_ts`.
#[tokio::test]
async fn a_reply_outside_a_thread_sends_no_thread_ts() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat.postMessage"))
        .and(body_json(serde_json::json!({ "channel": "D0DM", "text": "hi" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true, "channel": "D0DM", "ts": "1700000000.000900",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let dm = SlackTarget {
        channel: SlackChannelId::new("D0DM").expect("channel"),
        thread: None,
    };

    outbound(&server).send_text(dm, "hi").await.expect("posted");
}

/// A reply sent to a user id (a slash command from a DM) lands in their DM with
/// the app, under that DM's own id; `chat.update` takes only that id, so the
/// edits that show the reply growing go there, not to the user id.
#[tokio::test]
async fn a_reply_posted_to_a_user_is_edited_in_the_dm_slack_put_it_in() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat.postMessage"))
        .and(body_json(serde_json::json!({ "channel": "U42", "text": "hi" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true, "channel": "D0DM", "ts": "1700000000.000900",
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat.update"))
        .and(body_json(serde_json::json!({
            "channel": "D0DM", "ts": "1700000000.000900", "text": "hi there",
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true, "channel": "D0DM", "ts": "1700000000.000900",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let slack = outbound(&server);
    let user = SlackTarget {
        channel: SlackChannelId::new("U42").expect("user"),
        thread: None,
    };

    let sent = slack.send_text(user, "hi").await.expect("posted");
    assert_eq!(sent.channel, SlackChannelId::new("D0DM").expect("dm"));
    slack.edit_text(user, &sent, "hi there").await.expect("edited");
}
