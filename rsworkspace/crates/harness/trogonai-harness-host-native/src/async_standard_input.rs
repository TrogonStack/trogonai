//! Standard input that leaves the caller's executor free while no bytes arrive.

use std::collections::VecDeque;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Poll, Waker};
use std::thread::JoinHandle;

use async_trait::async_trait;
use rustix::event::{PollFd, PollFlags, poll};
use rustix::fd::OwnedFd;
use rustix::io::Errno;
use trogonai_harness_host::standard_input::{StandardInput, StandardInputError};

mod constants;
use constants::{BACKLOG_CAPACITY, READ_CAPACITY};

/// An executor-friendly, exclusive reader of the process's standard input.
///
/// Its host worker waits on input readiness and a private shutdown socket. Dropping
/// the adapter wakes and joins that worker, including while its input is idle.
/// Buffered input is bounded, and dropping a pending read never consumes bytes.
#[derive(Debug)]
pub struct NativeAsyncStandardInput {
    shared: Arc<Shared>,
    shutdown: UnixStream,
    worker: Option<JoinHandle<()>>,
}

impl NativeAsyncStandardInput {
    /// Reads a duplicate of process stdin without taking ownership of stdin itself.
    ///
    /// No other reader may consume stdin while this adapter is active.
    ///
    /// # Errors
    ///
    /// Returns [`StandardInputError::Failed`] if a descriptor or worker cannot be created.
    pub fn new() -> Result<Self, StandardInputError> {
        let input = rustix::io::fcntl_dupfd_cloexec(std::io::stdin(), 0).map_err(read_error)?;
        Self::from_fd(input)
    }

    /// Takes exclusive ownership of an input descriptor with stdin-like semantics.
    ///
    /// No other reader may consume from its underlying stream while this adapter
    /// is active. The descriptor is closed when the adapter is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`StandardInputError::Failed`] if the shutdown socket or worker cannot be created.
    pub fn from_fd(input: OwnedFd) -> Result<Self, StandardInputError> {
        let (shutdown, worker_shutdown) =
            UnixStream::pair().map_err(|error| StandardInputError::Failed(error.to_string()))?;
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                bytes: VecDeque::with_capacity(BACKLOG_CAPACITY),
                ended: None,
                stopped: false,
                waker: None,
            }),
            space: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("trogonai-async-stdin".to_owned())
            .spawn(move || carry_input(input, worker_shutdown, worker_shared))
            .map_err(|error| StandardInputError::Failed(error.to_string()))?;
        Ok(Self {
            shared,
            shutdown,
            worker: Some(worker),
        })
    }
}

#[async_trait(?Send)]
impl StandardInput for NativeAsyncStandardInput {
    async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, StandardInputError> {
        if buffer.is_empty() {
            return Ok(0);
        }
        futures_util::future::poll_fn(|context| {
            let mut state = self.shared.state.lock().unwrap_or_else(|error| error.into_inner());
            let count = buffer.len().min(state.bytes.len());
            if count != 0 {
                for byte in &mut buffer[..count] {
                    *byte = state.bytes.pop_front().expect("the buffered count was measured");
                }
                drop(state);
                self.shared.space.notify_one();
                return Poll::Ready(Ok(count));
            }
            if let Some(ended) = &state.ended {
                return Poll::Ready(match ended {
                    InputEnd::Eof => Ok(0),
                    InputEnd::Failed(error) => Err(error.clone()),
                });
            }
            state.waker = Some(context.waker().clone());
            Poll::Pending
        })
        .await
    }
}

impl Drop for NativeAsyncStandardInput {
    fn drop(&mut self) {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .stopped = true;
        self.shared.space.notify_one();
        let _ = self.shutdown.shutdown(std::net::Shutdown::Both);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Debug)]
struct Shared {
    state: Mutex<State>,
    space: Condvar,
}

#[derive(Debug)]
struct State {
    bytes: VecDeque<u8>,
    ended: Option<InputEnd>,
    stopped: bool,
    waker: Option<Waker>,
}

#[derive(Debug)]
enum InputEnd {
    Eof,
    Failed(StandardInputError),
}

fn carry_input(input: OwnedFd, shutdown: UnixStream, shared: Arc<Shared>) {
    let mut buffer = [0; READ_CAPACITY];
    loop {
        let mut state = shared.state.lock().unwrap_or_else(|error| error.into_inner());
        while state.bytes.len() == BACKLOG_CAPACITY && !state.stopped {
            state = shared.space.wait(state).unwrap_or_else(|error| error.into_inner());
        }
        if state.stopped {
            return;
        }
        let capacity = READ_CAPACITY.min(BACKLOG_CAPACITY - state.bytes.len());
        drop(state);

        let mut descriptors = [
            PollFd::new(&input, PollFlags::IN),
            PollFd::new(&shutdown, PollFlags::IN),
        ];
        match poll(&mut descriptors, None) {
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(error) => {
                finish_input(&shared, InputEnd::Failed(read_error(error)));
                return;
            }
        }
        if !descriptors[1].revents().is_empty() {
            return;
        }
        if descriptors[0].revents().is_empty() {
            continue;
        }
        match rustix::io::read(&input, &mut buffer[..capacity]) {
            Ok(0) => {
                finish_input(&shared, InputEnd::Eof);
                return;
            }
            Ok(count) => {
                let mut state = shared.state.lock().unwrap_or_else(|error| error.into_inner());
                state.bytes.extend(&buffer[..count]);
                let waker = state.waker.take();
                drop(state);
                if let Some(waker) = waker {
                    waker.wake();
                }
            }
            Err(Errno::INTR | Errno::WOULDBLOCK) => {}
            Err(error) => {
                finish_input(&shared, InputEnd::Failed(read_error(error)));
                return;
            }
        }
    }
}

fn finish_input(shared: &Shared, ended: InputEnd) {
    let mut state = shared.state.lock().unwrap_or_else(|error| error.into_inner());
    state.ended = Some(ended);
    let waker = state.waker.take();
    drop(state);
    if let Some(waker) = waker {
        waker.wake();
    }
}

fn read_error(error: Errno) -> StandardInputError {
    StandardInputError::Failed(error.to_string())
}

#[cfg(test)]
mod tests;
