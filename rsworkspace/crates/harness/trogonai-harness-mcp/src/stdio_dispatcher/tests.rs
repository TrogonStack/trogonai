use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedChild};

use super::*;

fn started(child: &ScriptedChild, max_frame_bytes: usize) -> Dispatcher {
    block_on(Dispatcher::start(child, Command::new("server"), 1, max_frame_bytes)).expect("the scripted child starts")
}

fn sent(child: &ScriptedChild) -> String {
    String::from_utf8(child.written().concat()).expect("the frames written are text")
}

#[derive(Debug, Default)]
struct Heard {
    notifications: Mutex<Vec<String>>,
    progress: Mutex<Vec<(u64, f64)>>,
}

impl NotificationSink for Heard {
    fn notify(&self, notification: &Value) {
        self.notifications
            .lock()
            .expect("heard poisoned")
            .push(notification.to_string());
    }
}

impl ProgressRouter for Heard {
    fn report(&self, request_id: u64, update: &Progress) {
        self.progress
            .lock()
            .expect("heard poisoned")
            .push((request_id, update.progress));
    }
}

struct ClosedPrecommit;

#[async_trait::async_trait(?Send)]
impl PrecommitHandle for ClosedPrecommit {
    async fn acquire_now(&mut self) -> Result<(), String> {
        Err("the transport is closed".to_owned())
    }

    fn release_now(&mut self) {}
}

#[test]
fn fragmented_oversized_input_is_fatal_and_a_fresh_generation_can_answer() {
    const LIMIT: usize = 8 * 1024;
    let child = ScriptedChild::new()
        .saying(vec![b'x'; LIMIT])
        .saying(vec![b'x'; LIMIT])
        .saying("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"stale\":true}}\n");
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let dispatcher = started(&child, LIMIT);
    assert_eq!(
        block_on(dispatcher.request(seams, RequestOptions::new(0, "{}", LIMIT))),
        Err(RequestError::ResponseFrameTooLarge)
    );
    assert!(!dispatcher.is_running());
    assert!(child.terminated());
    assert_eq!(
        block_on(dispatcher.request(seams, RequestOptions::new(1, "{}", LIMIT))),
        Err(RequestError::ConnectionClosed)
    );
    let fresh = ScriptedChild::new().saying("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"fresh\":true}}\n");
    let recovered = block_on(Dispatcher::start(&fresh, Command::new("server"), 2, LIMIT)).unwrap();
    assert_eq!(recovered.connection_generation(), 2);
    assert_eq!(
        block_on(recovered.request(seams, RequestOptions::new(1, "{}", LIMIT))),
        Ok("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"fresh\":true}}".to_owned())
    );
    assert!(recovered.is_running());
}

#[test]
fn a_request_is_answered_by_the_frame_carrying_its_id() {
    let child = ScriptedChild::new().saying("{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{}}\n");
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let dispatcher = started(&child, 4096);

    let request_id = dispatcher.reserve_request_id().expect("an id is free");
    let mut was_started = false;
    let mut options = RequestOptions::new(request_id, "{\"id\":0}", 4096);
    options.started = Some(&mut was_started);
    let answer = block_on(dispatcher.request(seams, options)).expect("the server answers");

    assert_eq!(answer, "{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{}}");
    assert!(was_started);
    assert_eq!(sent(&child), "{\"id\":0}\n");
    assert_eq!(dispatcher.pending_request_count(), 0);
}

#[test]
fn an_answer_larger_than_the_request_agreed_to_read_takes_the_connection_down() {
    let child =
        ScriptedChild::new().saying("{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{\"padding\":\"aaaaaaaaaaaaaaaa\"}}\n");
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let dispatcher = started(&child, 4096);

    let failure =
        block_on(dispatcher.request(seams, RequestOptions::new(0, "{}", 8))).expect_err("the answer is too large");

    assert_eq!(failure, RequestError::ResponseFrameTooLarge);
    assert!(!dispatcher.is_running());
    assert!(child.terminated());
}

#[test]
fn a_notification_reaches_the_sink_the_pump_was_given() {
    let child = ScriptedChild::new().saying("{\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\"}\n");
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let heard = Heard::default();
    let dispatcher = started(&child, 4096);

    block_on(dispatcher.pump(
        seams,
        Routes {
            notifications: Some(&heard),
            ..Routes::default()
        },
    ))
    .expect("the frame is read");

    assert_eq!(heard.notifications.lock().expect("heard poisoned").len(), 1);
}

#[test]
fn progress_is_reported_against_the_request_it_belongs_to() {
    let child = ScriptedChild::new().saying(
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\
             \"params\":{\"progressToken\":0,\"progress\":0.5}}\n",
    );
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let heard = Heard::default();
    let dispatcher = started(&child, 4096);

    let readiness = block_on(dispatcher.begin(seams, RequestOptions::new(0, "{}", 4096))).expect("the request is sent");
    assert!(readiness.committed().is_ok());

    block_on(dispatcher.pump(
        seams,
        Routes {
            progress: Some(&heard),
            ..Routes::default()
        },
    ))
    .expect("the frame is read");

    assert_eq!(*heard.progress.lock().expect("heard poisoned"), vec![(0_u64, 0.5_f64)]);
}

#[test]
fn a_question_nobody_was_there_to_answer_is_refused_on_the_pipe() {
    let child = ScriptedChild::new().saying("{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"roots/list\"}\n");
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let dispatcher = started(&child, 4096);

    block_on(dispatcher.pump(seams, Routes::default())).expect("the frame is read");

    assert_eq!(
        sent(&child),
        "{\"jsonrpc\":\"2.0\",\"id\":7,\"error\":{\"code\":-32601,\"message\":\"Method not found\"}}\n"
    );
}

#[test]
fn a_ping_from_the_server_is_answered_with_an_empty_result() {
    let child = ScriptedChild::new().saying("{\"jsonrpc\":\"2.0\",\"id\":\"srv-1\",\"method\":\"ping\"}\n");
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let dispatcher = started(&child, 4096);

    block_on(dispatcher.pump(seams, Routes::default())).expect("the frame is read");

    assert_eq!(sent(&child), "{\"jsonrpc\":\"2.0\",\"id\":\"srv-1\",\"result\":{}}\n");
}

struct WaitingQuestion(AtomicBool);

#[async_trait::async_trait(?Send)]
impl ServerRequestRouter for WaitingQuestion {
    fn ready(&self, _frame: &str) -> Result<(), String> {
        Ok(())
    }

    async fn route(&self, _frame: &str) -> Result<Option<String>, String> {
        futures_util::future::poll_fn(|_| {
            if self.0.load(Ordering::Acquire) {
                std::task::Poll::Ready(Ok(Some(
                    r#"{"jsonrpc":"2.0","id":99,"result":{"action":"accept"}}"#.to_owned(),
                )))
            } else {
                std::task::Poll::Pending
            }
        })
        .await
    }
}

#[test]
fn a_parent_final_response_waits_for_its_stdio_question_answer() {
    let child = ScriptedChild::new().saying(concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"elicitation/create\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{}}\n",
    ));
    let timer = FixedTimer::on(FixedClock::new());
    let dispatcher = started(&child, 4096);
    let question = WaitingQuestion(AtomicBool::new(false));
    let mut options = RequestOptions::new(0, r#"{"id":0}"#, 4096);
    options.routes.server_requests = Some(&question);
    let mut request = Box::pin(dispatcher.request(
        DispatcherSeams {
            clock: timer.clock(),
            timer: &timer,
        },
        options,
    ));
    assert!(
        request
            .as_mut()
            .poll(&mut std::task::Context::from_waker(futures_util::task::noop_waker_ref()))
            .is_pending()
    );
    assert_eq!(sent(&child), "{\"id\":0}\n");
    question.0.store(true, Ordering::Release);
    let result = block_on(request);
    assert_eq!(result, Ok(r#"{"jsonrpc":"2.0","id":0,"result":{}}"#.to_owned()));
    assert_eq!(
        sent(&child),
        "{\"id\":0}\n{\"jsonrpc\":\"2.0\",\"id\":99,\"result\":{\"action\":\"accept\"}}\n"
    );
    assert_eq!(dispatcher.pending_request_count(), 0);
}

#[test]
fn a_held_parent_result_cannot_override_cancellation_or_timeout() {
    for cancelled in [true, false] {
        let child = ScriptedChild::new().saying(concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"elicitation/create\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{}}\n",
        ));
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        let dispatcher = started(&child, 4096);
        let question = WaitingQuestion(AtomicBool::new(false));
        let cancel = AtomicBool::new(false);
        let mut options = RequestOptions::new(0, r#"{"id":0}"#, 4096);
        options.routes.server_requests = Some(&question);
        options.control.cancel_flag = Some(&cancel);
        let mut request = Box::pin(dispatcher.request(
            DispatcherSeams {
                clock: &clock,
                timer: &timer,
            },
            options,
        ));
        assert!(
            request
                .as_mut()
                .poll(&mut std::task::Context::from_waker(futures_util::task::noop_waker_ref()))
                .is_pending()
        );
        if cancelled {
            cancel.store(true, Ordering::Release);
        } else {
            clock.advance(Duration::from_secs(31));
        }
        assert_eq!(
            block_on(request),
            Err(if cancelled {
                RequestError::Cancelled
            } else {
                RequestError::TimedOut
            })
        );
        assert_eq!(sent(&child), "{\"id\":0}\n");
        assert_eq!(dispatcher.pending_request_count(), 0);
    }
}

#[test]
fn a_bad_frame_after_a_held_parent_response_still_fails_the_connection() {
    let child = ScriptedChild::new().saying(concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"elicitation/create\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{}}\n",
        "invalid-json\n",
    ));
    let timer = FixedTimer::on(FixedClock::new());
    let dispatcher = started(&child, 4096);
    let question = WaitingQuestion(AtomicBool::new(false));
    let mut options = RequestOptions::new(0, r#"{"id":0}"#, 4096);
    options.routes.server_requests = Some(&question);
    let result = block_on(dispatcher.request(
        DispatcherSeams {
            clock: timer.clock(),
            timer: &timer,
        },
        options,
    ));
    assert_eq!(result, Err(RequestError::Frame(crate::stdio::FrameError::InvalidJson)));
    assert!(!dispatcher.is_running());
    assert!(child.terminated());
    assert_eq!(sent(&child), "{\"id\":0}\n");
}

#[test]
fn the_server_cancelling_a_subscription_ends_it() {
    let child = ScriptedChild::new().saying(
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\
             \"params\":{\"requestId\":0}}\n",
    );
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let dispatcher = started(&child, 4096);

    let mut options = RequestOptions::new(0, "{}", 4096);
    options.purpose = RequestPurpose::Subscription;
    block_on(dispatcher.begin(seams, options)).expect("the subscription is sent");
    block_on(dispatcher.pump(seams, Routes::default())).expect("the frame is read");

    assert_eq!(dispatcher.take_answer(0), Some(Err(RequestError::RequestCancelled)));
}

#[test]
fn the_pipe_ending_fails_everything_still_waiting() {
    let child = ScriptedChild::new();
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let dispatcher = started(&child, 4096);

    block_on(dispatcher.begin(seams, RequestOptions::new(0, "{}", 4096))).expect("the request is sent");
    let failure = block_on(dispatcher.pump(seams, Routes::default())).expect_err("the pipe is empty");

    assert_eq!(failure, RequestError::ConnectionClosed);
    assert_eq!(dispatcher.take_answer(0), Some(Err(RequestError::ConnectionClosed)));
}

#[test]
fn a_malformed_reply_to_a_pending_request_fails_only_that_request() {
    let child = ScriptedChild::new()
        .saying("{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{},\"error\":{\"code\":1,\"message\":\"x\"}}\n")
        .saying("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n");
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let dispatcher = started(&child, 4096);

    block_on(dispatcher.begin(seams, RequestOptions::new(0, "{}", 4096))).expect("the first request is sent");
    block_on(dispatcher.begin(seams, RequestOptions::new(1, "{}", 4096))).expect("the second request is sent");
    block_on(dispatcher.pump(seams, Routes::default())).expect("one bad reply does not end the connection");
    block_on(dispatcher.pump(seams, Routes::default())).expect("the next reply is read");

    assert_eq!(
        dispatcher.take_answer(0),
        Some(Err(RequestError::Frame(crate::stdio::FrameError::InvalidJson)))
    );
    assert_eq!(
        dispatcher.take_answer(1),
        Some(Ok("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}".to_owned()))
    );
    assert!(dispatcher.is_running());
}

#[test]
fn a_malformed_reply_nobody_is_waiting_for_still_takes_the_connection_down() {
    let child = ScriptedChild::new().saying("{\"jsonrpc\":\"2.0\",\"id\":7}\n");
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let dispatcher = started(&child, 4096);

    let failure = block_on(dispatcher.pump(seams, Routes::default())).expect_err("no pending request owns that id");

    assert_eq!(failure, RequestError::Frame(crate::stdio::FrameError::InvalidJson));
    assert!(!dispatcher.is_running());
}

#[test]
fn a_second_request_under_the_same_id_is_refused() {
    let child = ScriptedChild::new();
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let dispatcher = started(&child, 4096);

    block_on(dispatcher.begin(seams, RequestOptions::new(0, "{}", 4096))).expect("the request is sent");
    let failure = block_on(dispatcher.begin(seams, RequestOptions::new(0, "{}", 4096))).expect_err("the id is taken");

    assert_eq!(failure, RequestError::DuplicateRequestId);
}

#[test]
fn a_precommit_that_refuses_leaves_the_pipe_untouched() {
    let child = ScriptedChild::new();
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let dispatcher = started(&child, 4096);

    let mut precommit = ClosedPrecommit;
    let mut was_started = true;
    let mut options = RequestOptions::new(0, "{}", 4096);
    options.precommit = Some(&mut precommit);
    options.started = Some(&mut was_started);
    let failure = block_on(dispatcher.request(seams, options)).expect_err("the precommit refuses");

    assert_eq!(failure, RequestError::PrecommitRefused);
    assert!(!was_started);
    assert!(child.written().is_empty());
    assert!(dispatcher.is_running());
    assert_eq!(dispatcher.pending_request_count(), 0);
}

#[test]
fn a_committed_request_that_runs_out_of_time_tells_the_server_so() {
    let child = ScriptedChild::new();
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let dispatcher = started(&child, 4096);

    let mut options = RequestOptions::new(0, "{\"id\":0}", 4096);
    options.control.deadline = Some(Deadline::at(Duration::ZERO));
    let failure = block_on(dispatcher.request(seams, options)).expect_err("the time is up");

    assert_eq!(failure, RequestError::TimedOut);
    assert_eq!(
        sent(&child),
        format!(
            "{{\"id\":0}}\n{}\n",
            build_cancellation(0, RequestError::TimedOut.name())
        )
    );
}

#[test]
fn a_shutdown_closes_the_input_and_waits_for_the_child() {
    let child = ScriptedChild::new();
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let dispatcher = started(&child, 4096);

    block_on(dispatcher.begin(seams, RequestOptions::new(0, "{}", 4096))).expect("the request is sent");
    block_on(dispatcher.shutdown(seams));

    assert!(child.input_closed());
    assert!(child.reaped());
    assert!(!dispatcher.is_running());
    assert_eq!(dispatcher.take_answer(0), Some(Err(RequestError::ConnectionClosed)));
}

#[test]
fn a_connection_that_is_not_running_has_no_ids_to_give() {
    let child = ScriptedChild::new();
    let timer = FixedTimer::on(FixedClock::new());
    let seams = DispatcherSeams {
        clock: timer.clock(),
        timer: &timer,
    };
    let dispatcher = started(&child, 4096);

    assert_eq!(dispatcher.reserve_request_id(), Ok(0));
    assert_eq!(dispatcher.reserve_request_id(), Ok(1));
    block_on(dispatcher.shutdown_forced(seams));

    assert_eq!(dispatcher.reserve_request_id(), Err(RequestError::ConnectionClosed));
}
