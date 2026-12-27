//! Removing the consumer behind a read that is over.

use async_nats::jetstream::stream::Stream;

/// Deletes a consumer that served one read when its reader is done, however the read ended.
///
/// The server keeps an abandoned consumer until it times out, and refuses new ones on a stream that
/// has too many. Reads that follow each other closely would get there.
///
/// Drop the consumer's messages first: an ordered stream replaces a consumer that disappears.
#[derive(Debug)]
pub struct ReadConsumer {
    /// Boxed, because the handle carries the whole stream configuration and readers live in futures.
    stream: Box<Stream>,
    name: String,
}

impl ReadConsumer {
    pub fn new(stream: &Stream, name: &str) -> Self {
        Self {
            stream: Box::new(stream.clone()),
            name: name.to_owned(),
        }
    }
}

impl Drop for ReadConsumer {
    fn drop(&mut self) {
        // Without a runtime the process is stopping, and the server times the consumer out.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let stream = self.stream.clone();
        let name = std::mem::take(&mut self.name);
        runtime.spawn(async move {
            if let Err(error) = stream.delete_consumer(&name).await {
                tracing::debug!(consumer = name, %error, "a finished read left its consumer to time out");
            }
        });
    }
}
