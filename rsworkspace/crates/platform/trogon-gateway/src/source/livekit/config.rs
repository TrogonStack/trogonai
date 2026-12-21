use trogon_nats::jetstream::StreamMaxAge;
use trogon_nats::{DottedNatsToken, NatsToken};
use trogon_std::NonZeroDuration;

use super::{LiveKitApiKey, LiveKitApiSecret};

#[derive(Clone)]
pub struct LiveKitConfig {
    pub api_key: LiveKitApiKey,
    pub api_secret: LiveKitApiSecret,
    pub subject_prefix: DottedNatsToken,
    pub stream_name: NatsToken,
    pub stream_max_age: StreamMaxAge,
    pub nats_ack_timeout: NonZeroDuration,
    pub token_leeway: NonZeroDuration,
}

#[cfg(test)]
mod tests;
