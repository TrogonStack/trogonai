use std::cell::Cell;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedChild};
use trogonai_harness_host::process::Command;

use super::*;

const ACK: &str = concat!(
    r#"{"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged","params":"#,
    r#"{"_meta":{"io.modelcontextprotocol/subscriptionId":0},"notifications":{"toolsListChanged":true}}}"#,
    "\n",
);
const CHANGED: &str = concat!(
    r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":"#,
    r#"{"_meta":{"io.modelcontextprotocol/subscriptionId":0}}}"#,
    "\n",
);
const DONE: &str = concat!(
    r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","#,
    r#""_meta":{"io.modelcontextprotocol/subscriptionId":0}}}"#,
    "\n",
);

const TOOLS: Filters<'static> = Filters {
    tools_list_changed: true,
    resources_list_changed: false,
    prompts_list_changed: false,
    elicitation_complete: false,
    resource_subscriptions: &[],
};

fn stdio_listener<'call>(dispatcher: &'call mut Dispatcher, deadline: Deadline) -> Listener<'call> {
    Listener::for_stdio(StdioOpening {
        dispatcher,
        protocol: Protocol::Modern,
        connection_generation: 1,
        request_id: 0,
        subscription_generation: 0,
        filters: TOOLS,
        startup_deadline: Some(deadline),
        startup_cancel_flag: None,
        app_version: "0.1.0",
    })
    .expect("a startup deadline was given")
}

#[test]
fn a_subscription_is_live_once_the_server_says_it_granted_the_filters() {
    let child = ScriptedChild::new().saying(ACK).saying(DONE);
    let timer = FixedTimer::on(FixedClock::new());
    let seams = ListenerSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let mut dispatcher =
        block_on(Dispatcher::start(&child, Command::new("server"), 1, 4096)).expect("the scripted child starts");
    let deadline = Deadline::after(timer.clock(), Duration::from_secs(5));
    let mut listener = stdio_listener(&mut dispatcher, deadline);

    block_on(listener.run(seams));

    let state = listener.state();
    assert!(state.is_acknowledged());
    assert_eq!(state.finish_reason(), FinishReason::Closed);
    assert!(state.is_finished());
}

#[test]
fn a_change_that_arrives_while_the_subscription_is_open_invalidates_it() {
    let child = ScriptedChild::new().saying(ACK).saying(CHANGED).saying(DONE);
    let timer = FixedTimer::on(FixedClock::new());
    let seams = ListenerSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let mut dispatcher =
        block_on(Dispatcher::start(&child, Command::new("server"), 1, 4096)).expect("the scripted child starts");
    let deadline = Deadline::after(timer.clock(), Duration::from_secs(5));
    let mut listener = stdio_listener(&mut dispatcher, deadline);

    block_on(listener.run(seams));

    let state = listener.state();
    assert!(state.has_invalidation());
    assert_eq!(state.invalidation_generation(), 1);
    assert_eq!(state.notification_stats().seen, 1);
}

#[test]
fn a_server_that_grants_more_than_was_asked_for_ends_the_subscription() {
    const WIDENED: &str = concat!(
        r#"{"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged","params":"#,
        r#"{"_meta":{"io.modelcontextprotocol/subscriptionId":0},"notifications":"#,
        r#"{"toolsListChanged":true,"promptsListChanged":true}}}"#,
        "\n",
    );
    let child = ScriptedChild::new().saying(WIDENED);
    let timer = FixedTimer::on(FixedClock::new());
    let seams = ListenerSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let mut dispatcher =
        block_on(Dispatcher::start(&child, Command::new("server"), 1, 4096)).expect("the scripted child starts");
    let deadline = Deadline::after(timer.clock(), Duration::from_secs(5));
    let mut listener = stdio_listener(&mut dispatcher, deadline);

    block_on(listener.run(seams));

    let state = listener.state();
    assert!(state.is_unsupported());
    assert!(!state.is_acknowledged());
    assert_eq!(state.finish_reason(), FinishReason::Unsupported);
}

#[test]
fn the_listen_request_names_only_the_filters_that_were_opened() {
    let child = ScriptedChild::new().saying(DONE);
    let timer = FixedTimer::on(FixedClock::new());
    let seams = ListenerSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let mut dispatcher =
        block_on(Dispatcher::start(&child, Command::new("server"), 1, 4096)).expect("the scripted child starts");
    let deadline = Deadline::after(timer.clock(), Duration::from_secs(5));
    let mut listener = stdio_listener(&mut dispatcher, deadline);

    block_on(listener.run(seams));

    let sent = String::from_utf8(child.written().concat()).expect("the frames written are text");
    assert!(sent.contains(r#""method":"subscriptions/listen""#), "{sent}");
    assert!(sent.contains(r#""toolsListChanged":true"#), "{sent}");
    assert!(!sent.contains("promptsListChanged"), "{sent}");
}

#[test]
fn a_legacy_subscription_listens_on_the_transports_own_reader() {
    let timer = FixedTimer::on(FixedClock::new());
    let seams = ListenerSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let mut listener = Listener::for_legacy_stdio_with_notifications(
        1,
        0,
        TOOLS,
        "0.1.0",
        Passthrough {
            source: NotificationSource {
                server_name: "server",
                connection_generation: 1,
                client_generation: 1,
                auth_generation: 1,
            },
            sink: &Elsewhere,
        },
    );

    block_on(listener.run(seams));

    let state = listener.state();
    assert!(state.is_finished());
    assert_eq!(state.finish_reason(), FinishReason::Running);
    assert!(!state.requires_acknowledgement());
}

struct Elsewhere;

impl PassthroughSink for Elsewhere {
    fn deliver(&self, _source: NotificationSource<'_>, _notification: &Value) {}
}

#[test]
fn a_notification_for_a_filter_nobody_opened_changes_nothing() {
    let listener = Listener::for_legacy_sse(&NeverFinished, 1, 0, TOOLS, "0.1.0");
    let notifications = listener.notifications();

    notifications.notify(
        &serde_json::from_str(r#"{"jsonrpc":"2.0","method":"notifications/prompts/list_changed","params":{}}"#)
            .expect("the frame is JSON"),
    );

    assert!(!listener.state().has_any_invalidation());
    assert_eq!(listener.state().notification_stats().seen, 0);
}

#[test]
fn the_same_change_twice_over_is_one_refresh() {
    let listener = Listener::for_legacy_sse(&NeverFinished, 1, 0, TOOLS, "0.1.0");
    let notifications = listener.notifications();
    let changed: Value =
        serde_json::from_str(r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{}}"#)
            .expect("the frame is JSON");

    notifications.notify(&changed);
    notifications.notify(&changed);

    let state = listener.state();
    assert_eq!(state.notification_stats().seen, 2);
    assert_eq!(state.notification_stats().coalesced, 1);
    assert_eq!(state.invalidation_generation(), 2);
}

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<crate::tool_subscription::ReaderFinish> {
        None
    }
}

#[test]
fn a_server_that_wants_credentials_ends_the_subscription() {
    let timer = FixedTimer::on(FixedClock::new());
    let seams = ListenerSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let refusing = ScriptedListener::refusing(ListenerRefusalError::AuthenticationRequired);
    let mut listener = Listener::for_http("server", &refusing, 1, 0, 0, TOOLS, "0.1.0");

    block_on(listener.run(seams));

    assert_eq!(listener.state().finish_reason(), FinishReason::AuthenticationRequired);
    assert_eq!(refusing.attempts.get(), 1);
}

#[test]
fn a_listen_that_merely_failed_is_opened_again() {
    let timer = FixedTimer::on(FixedClock::new());
    let seams = ListenerSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let flaky = ScriptedListener::refusing(ListenerRefusalError::Refused {
        reason: String::from("the connection dropped"),
    });
    let mut listener = Listener::for_http("server", &flaky, 1, 0, 0, TOOLS, "0.1.0");

    block_on(listener.run(seams));

    assert_eq!(listener.state().finish_reason(), FinishReason::Closed);
    assert_eq!(flaky.attempts.get(), 2);
    assert_eq!(listener.state().identity().generation, 1);
}

struct ScriptedListener {
    first: ListenerRefusalError,
    attempts: Cell<u32>,
}

impl ScriptedListener {
    fn refusing(first: ListenerRefusalError) -> Self {
        Self {
            first,
            attempts: Cell::new(0),
        }
    }
}

#[async_trait(?Send)]
impl HttpListener for ScriptedListener {
    async fn listen(&self, listen: HttpListen<'_>) -> Result<String, ListenerRefusalError> {
        self.attempts.set(self.attempts.get() + 1);
        if self.attempts.get() == 1 {
            return Err(self.first.clone());
        }
        assert!(listen.request_body.contains("subscriptions/listen"));
        Ok(DONE.trim_end().to_owned())
    }
}
