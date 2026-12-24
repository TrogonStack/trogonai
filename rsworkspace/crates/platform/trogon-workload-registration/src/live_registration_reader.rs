use async_nats::jetstream::{self, stream::Stream};
use async_nats::{Client, connection::State};
use std::time::SystemTime;
use tokio::time::{Instant, timeout};
use trogon_workload_identity::RegistrationSet;

use crate::constants::{LIVE_READ_TIMEOUT, LIVE_STREAM_RECHECK_INTERVAL};
use crate::live_registration_cursor::LiveRegistrationCursor;
use crate::{LiveReadError, LiveRegistration};

/// Follows one scope's live registration, the snapshot the registration producer last published to the scope's live
/// bucket (ADR#0098). The egress proxy and the credential broker both read through it.
///
/// The first read, and the first read after a failure or a reconnect, opens the bucket's stream and refuses it unless
/// it is the protected profile the producer provisions ([`LiveRegistration::check_stream`]) and the incarnation first
/// trusted. Later reads fetch only the scope's last entry, and re-check the stream only when that entry changed or
/// [`LIVE_STREAM_RECHECK_INTERVAL`](crate::LIVE_STREAM_RECHECK_INTERVAL) has passed since the last check. An
/// entry is accepted only as an exact put on the scope's subject that neither goes back to an earlier sequence, nor
/// changes the content of a sequence already read, nor rolls back a set already accepted.
///
/// Every failure leaves the reader to re-open the stream on its next read, and the next accepted read hands its set
/// out again, so the caller can withdraw on failure and restore on success. Pace reads with
/// [`LiveReadBackoff`](crate::LiveReadBackoff).
pub struct LiveRegistrationReader {
    jetstream: jetstream::Context,
    stream: Option<Stream>,
    checked: Instant,
    connection: Option<Connection>,
    cursor: LiveRegistrationCursor,
}

impl LiveRegistrationReader {
    /// Reads `live` through `jetstream`. The caller must authenticate the NATS server and connect as a reader scoped
    /// to the bucket.
    pub fn new(jetstream: jetstream::Context, live: LiveRegistration) -> Self {
        Self {
            jetstream,
            stream: None,
            checked: Instant::now(),
            connection: None,
            cursor: LiveRegistrationCursor::new(live),
        }
    }

    pub fn live(&self) -> &LiveRegistration {
        self.cursor.live()
    }

    /// Hands the last set out again on the next accepted read. Call it when the set could not be applied.
    pub fn invalidate(&mut self) {
        self.cursor.invalidate();
    }

    /// Reads the scope's entry once, within a bounded time. Returns the set to apply, or `None` when the entry is the
    /// one already handed out.
    pub async fn read(&mut self) -> Result<Option<RegistrationSet>, LiveReadError> {
        let result = timeout(LIVE_READ_TIMEOUT, self.read_once())
            .await
            .unwrap_or(Err(LiveReadError::Timeout));
        if result.is_err() {
            self.stream = None;
            self.cursor.invalidate();
        }
        result
    }

    async fn read_once(&mut self) -> Result<Option<RegistrationSet>, LiveReadError> {
        let client = self.jetstream.client();
        let connection = Connection::current(&client)?;
        if self
            .connection
            .replace(connection.clone())
            .is_some_and(|before| before != connection)
        {
            return Err(LiveReadError::Reconnected);
        }
        let opened = self.stream.is_none();
        let stream = match &mut self.stream {
            Some(stream) => stream,
            None => {
                let stream = self
                    .jetstream
                    .get_stream(format!("KV_{}", self.cursor.live().bucket()))
                    .await
                    .map_err(LiveReadError::Bucket)?;
                let info = stream.cached_info();
                self.cursor.check_stream(&info.config, info.created)?;
                self.checked = Instant::now();
                self.stream.insert(stream)
            }
        };
        let message = stream
            .get_last_raw_message_by_subject(&self.cursor.live().subject())
            .await
            .map_err(LiveReadError::Entry)?;
        if !opened && (self.cursor.is_new(message.sequence) || self.checked.elapsed() >= LIVE_STREAM_RECHECK_INTERVAL) {
            let info = stream.get_info().await.map_err(LiveReadError::Information)?;
            self.cursor.check_stream(&info.config, info.created)?;
            self.checked = Instant::now();
        }
        let set = self.cursor.entry(
            message.sequence,
            message.subject.as_str(),
            &message.headers,
            &message.payload,
            SystemTime::now(),
        )?;
        let after = Connection::current(&client)?;
        if after != connection {
            self.connection = Some(after);
            return Err(LiveReadError::Disconnected);
        }
        Ok(set)
    }
}

/// The server and client identifiers of one NATS connection. A reconnect changes them, and replies across a change
/// are not trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Connection {
    server: String,
    client: u64,
}

impl Connection {
    fn current(client: &Client) -> Result<Self, LiveReadError> {
        let info = client.server_info();
        if client.connection_state() != State::Connected || info.server_id.is_empty() || info.client_id == 0 {
            return Err(LiveReadError::Disconnected);
        }
        Ok(Self {
            server: info.server_id,
            client: info.client_id,
        })
    }
}
