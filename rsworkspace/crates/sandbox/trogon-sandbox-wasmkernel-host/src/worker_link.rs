use std::io;
use std::process;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use trogon_sandbox_wasmkernel_protocol::{ErrorCode, Frame, HostMessage, ProtocolVersion, RequestId, WorkerMessage};

use crate::constants::QUEUED_MESSAGES;
use crate::host_error::HostError;

/// The way back to the worker: one frame at a time on stdout, from any thread.
#[derive(Clone, Default)]
pub(crate) struct WorkerLink(Arc<Mutex<()>>);

impl WorkerLink {
    pub(crate) fn send(&self, message: HostMessage) {
        self.send_with(message, Vec::new());
    }

    /// A frame that cannot be written leaves the worker without an answer it waits for, so the process ends.
    pub(crate) fn send_with(&self, message: HostMessage, payload: Vec<u8>) {
        let _turn = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let written = Frame::new(message, payload).and_then(|frame| frame.write_to(&mut io::stdout().lock()));
        if let Err(error) = written {
            tracing::error!(%error, "the worker no longer reads");
            process::exit(1);
        }
    }

    pub(crate) fn send_error(&self, id: Option<RequestId>, code: ErrorCode, message: String) {
        self.send(HostMessage::Error { id, code, message });
    }

    /// Tells the worker why the host fails, then ends the process.
    fn fail(&self, error: &HostError) -> ! {
        tracing::error!(%error, "the host failed");
        self.send_error(None, error.code(), error.to_string());
        process::exit(1)
    }

    /// Reads the worker's messages on a thread of their own. The end of stdin ends the process at once, whatever the
    /// sandbox does, and with it the sandbox.
    pub(crate) fn listen(&self) -> io::Result<Receiver<Frame<WorkerMessage>>> {
        let (messages, received) = mpsc::sync_channel(QUEUED_MESSAGES);
        let link = self.clone();
        thread::Builder::new().name("worker-messages".into()).spawn(move || {
            match forward(&mut io::stdin().lock(), &messages) {
                Ok(()) => process::exit(0),
                Err(e) => link.fail(&e),
            }
        })?;
        Ok(received)
    }
}

/// Queues the worker's messages until it closes the stream.
fn forward(stdin: &mut impl io::Read, messages: &SyncSender<Frame<WorkerMessage>>) -> Result<(), HostError> {
    let Some(first) = Frame::read_from(stdin)? else {
        return Ok(());
    };
    match first.message() {
        WorkerMessage::Hello { version } if version.is_current() => {}
        WorkerMessage::Hello { version } => return Err(HostError::Version { theirs: *version }),
        _ => return Err(HostError::OutOfTurn("the first message must be hello")),
    }
    while let Some(frame) = Frame::read_from(stdin)? {
        if matches!(frame.message(), WorkerMessage::Hello { .. }) {
            return Err(HostError::OutOfTurn("hello came twice"));
        }
        // Waiting for room would hide the end of stdin.
        if messages.try_send(frame).is_err() {
            return Err(HostError::OutOfTurn("too many messages wait for the host"));
        }
    }
    Ok(())
}

pub(crate) fn hello() -> HostMessage {
    HostMessage::Hello {
        version: ProtocolVersion::CURRENT,
    }
}

#[cfg(test)]
mod tests;
