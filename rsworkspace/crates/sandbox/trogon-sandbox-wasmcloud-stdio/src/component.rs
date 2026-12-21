use std::cell::RefCell;
use std::future::Future;
use std::task::{Poll, Waker};

use wit_bindgen::rt::async_support::{FutureReader, StreamReader, StreamResult, spawn_local};

use crate::bindings::exports::trogonstack::sandbox_wasmcloud::capture::{Captured, Guest as CaptureGuest};
use crate::bindings::exports::wasi::cli::{stderr, stdout};
use crate::bindings::wasi::cli::types::ErrorCode;
use crate::bindings::wasi::clocks::monotonic_clock;
use crate::bindings::{Component, wit_future};
use crate::constants::{DRAIN_TIMEOUT_NS, READ_CHUNK_BYTES};
use crate::pending_stream::PendingStream;
use crate::state::State;
use crate::stream_kind::StreamKind;

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::new());
}

/// Runs `f` on the shared state. `None` only if the state is already borrowed,
/// which no code path here allows, so callers fall back to a harmless default
/// instead of panicking.
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|cell| cell.try_borrow_mut().ok().map(|mut state| f(&mut state)))
}

fn enqueue(rx: StreamReader<u8>, kind: StreamKind) -> FutureReader<Result<(), ErrorCode>> {
    let (done, fut) = wit_future::new(|| Ok(()));
    let waker = with_state(|s| {
        s.outstanding += 1;
        s.queue.push(PendingStream { rx, done, kind });
        s.serve_waker.take()
    })
    .flatten();
    wake(waker);
    fut
}

fn wake(waker: Option<Waker>) {
    if let Some(w) = waker {
        w.wake();
    }
}

async fn read_all(pending: PendingStream) {
    let PendingStream { mut rx, done, kind } = pending;
    loop {
        let (status, chunk) = rx.read(Vec::with_capacity(READ_CHUNK_BYTES)).await;
        with_state(|s| match kind {
            StreamKind::Stdout => s.stdout.push(&chunk),
            StreamKind::Stderr => s.stderr.push(&chunk),
        });
        if !matches!(status, StreamResult::Complete(_)) {
            break;
        }
    }
    let waker = with_state(|s| {
        s.outstanding = s.outstanding.saturating_sub(1);
        s.take_waker.take()
    })
    .flatten();
    wake(waker);
    let _ = done.write(Ok(())).await;
}

impl stdout::Guest for Component {
    fn write_via_stream(data: StreamReader<u8>) -> FutureReader<Result<(), stdout::ErrorCode>> {
        enqueue(data, StreamKind::Stdout)
    }
}

impl stderr::Guest for Component {
    fn write_via_stream(data: StreamReader<u8>) -> FutureReader<Result<(), stderr::ErrorCode>> {
        enqueue(data, StreamKind::Stderr)
    }
}

impl CaptureGuest for Component {
    async fn serve() {
        // The runner serves `/run` once per instance, so this runs once per instance. Reset anyway,
        // so an instance the host reuses never starts out marked finished.
        with_state(|s| s.finished = false);
        std::future::poll_fn(|cx| {
            let (batch, finished) = with_state(|s| {
                s.serve_waker = Some(cx.waker().clone());
                (std::mem::take(&mut s.queue), s.finished)
            })
            .unwrap_or_default();
            for pending in batch {
                spawn_local(read_all(pending));
            }
            if finished { Poll::Ready(()) } else { Poll::Pending }
        })
        .await
    }

    async fn take() -> Captured {
        // Guests may keep writing after `run` returns, so wait (bounded) for
        // every handed-over stream to close.
        let mut timer = Box::pin(monotonic_clock::wait_for(DRAIN_TIMEOUT_NS));
        std::future::poll_fn(|cx| {
            if with_state(|s| s.outstanding == 0).unwrap_or(true) {
                return Poll::Ready(());
            }
            with_state(|s| s.take_waker = Some(cx.waker().clone()));
            timer.as_mut().poll(cx)
        })
        .await;
        let (captured, waker) = with_state(|s| {
            s.finished = true;
            s.outstanding = 0;
            let (stdout, stdout_truncated) = s.stdout.take();
            let (stderr, stderr_truncated) = s.stderr.take();
            (
                Captured {
                    stdout,
                    stderr,
                    stdout_truncated,
                    stderr_truncated,
                },
                s.serve_waker.take(),
            )
        })
        .unwrap_or_else(|| {
            (
                Captured {
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                },
                None,
            )
        });
        wake(waker);
        captured
    }
}
