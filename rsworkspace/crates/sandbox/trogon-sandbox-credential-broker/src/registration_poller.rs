use std::time::SystemTime;

use async_nats::jetstream;
use async_nats::jetstream::kv::{Operation, Store};
use tokio::time::{MissedTickBehavior, interval, timeout};
use tokio_util::sync::CancellationToken;
use trogon_nats::jetstream::strict_kv::strict_native_kv_operation;
use trogon_workload_registration::LiveRegistration;

use crate::WorkloadRegistrations;
use crate::constants::{REGISTRATION_POLL_INTERVAL, REGISTRATION_REQUEST_TIMEOUT};
use crate::registration_poll_error::RegistrationPollError;

struct OpenStream {
    store: Store,
    created: Option<async_nats::datetime::DateTime>,
    sequence: u64,
}

/// Keeps one scope's set in [`WorkloadRegistrations`] equal to the snapshot the registration producer last published
/// to its live bucket (ADR#0098).
///
/// Every [`REGISTRATION_POLL_INTERVAL`] it checks the bucket's stream is still the protected profile the producer
/// provisions and the same stream it first opened, then reads the scope's last entry. A new put is decoded and
/// replaces the scope's set. Any failure withdraws the scope, so attestation fails closed; a later good read restores
/// it. The bucket may appear after the broker starts.
pub(crate) struct RegistrationPoller {
    jetstream: jetstream::Context,
    live: LiveRegistration,
    scope: String,
    subject: String,
    registrations: WorkloadRegistrations,
    stream: Option<OpenStream>,
}

impl RegistrationPoller {
    pub(crate) fn new(
        jetstream: jetstream::Context,
        live: LiveRegistration,
        registrations: WorkloadRegistrations,
    ) -> Self {
        let scope = live.key();
        let subject = live.subject();
        Self {
            jetstream,
            live,
            scope,
            subject,
            registrations,
            stream: None,
        }
    }

    pub(crate) async fn run(mut self, shutdown: CancellationToken) {
        let mut ticks = interval(REGISTRATION_POLL_INTERVAL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                _ = ticks.tick() => {
                    if let Err(error) = self.refresh().await {
                        tracing::warn!(scope = %self.scope, %error, "grant registrations unavailable");
                    }
                }
            }
        }
        self.registrations.withdraw(&self.scope);
    }

    pub(crate) async fn refresh(&mut self) -> Result<(), RegistrationPollError> {
        let result = timeout(REGISTRATION_REQUEST_TIMEOUT, self.read())
            .await
            .unwrap_or(Err(RegistrationPollError::Timeout));
        if result.is_err() {
            self.registrations.withdraw(&self.scope);
        }
        result
    }

    async fn read(&mut self) -> Result<(), RegistrationPollError> {
        let stream = match &mut self.stream {
            Some(stream) => stream,
            None => {
                let store = self
                    .jetstream
                    .get_key_value(self.live.bucket())
                    .await
                    .map_err(RegistrationPollError::Bucket)?;
                self.stream.insert(OpenStream {
                    store,
                    created: None,
                    sequence: 0,
                })
            }
        };
        let info = stream
            .store
            .stream
            .get_info()
            .await
            .map_err(RegistrationPollError::Information)?;
        self.live
            .check_stream(&info.config)
            .map_err(RegistrationPollError::Stream)?;
        if *stream.created.get_or_insert(info.created) != info.created {
            return Err(RegistrationPollError::Incarnation);
        }
        let message = stream
            .store
            .stream
            .get_last_raw_message_by_subject(&self.subject)
            .await
            .map_err(RegistrationPollError::Entry)?;
        if message.sequence < stream.sequence {
            return Err(RegistrationPollError::Revision);
        }
        if message.sequence == stream.sequence && self.registrations.holds(&self.scope) {
            return Ok(());
        }
        stream.sequence = message.sequence;
        let operation =
            strict_native_kv_operation(Some(&message.headers)).map_err(|_| RegistrationPollError::Removed)?;
        if message.subject.as_str() != self.subject || operation != Operation::Put {
            return Err(RegistrationPollError::Removed);
        }
        let set = self
            .live
            .decode(&message.payload, SystemTime::now())
            .map_err(RegistrationPollError::Projection)?;
        if !self.registrations.replace(&self.scope, set) {
            return Err(RegistrationPollError::Rollback);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
