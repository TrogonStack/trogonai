use async_nats::jetstream::stream::{Config, DiscardPolicy, RetentionPolicy, StorageType};

use crate::acp_prefix::AcpPrefix;
use crate::constants::{CLIENT_OPS_MAX_AGE, DEFAULT_STREAM_MAX_AGE};
use std::time::Duration;

/// The JetStream stream that captures a subject's messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpStream {
    Commands,
    Responses,
    ClientOps,
    Global,
    GlobalExt,
}

impl AcpStream {
    pub const ALL: [AcpStream; 5] = [
        Self::Commands,
        Self::Responses,
        Self::ClientOps,
        Self::Global,
        Self::GlobalExt,
    ];

    pub fn suffix(&self) -> &'static str {
        match self {
            Self::Commands => "COMMANDS",
            Self::Responses => "RESPONSES",
            Self::ClientOps => "CLIENT_OPS",
            Self::Global => "GLOBAL",
            Self::GlobalExt => "GLOBAL_EXT",
        }
    }

    pub fn stream_name(&self, prefix: &AcpPrefix) -> String {
        format!("{}_{}", prefix.as_str().to_uppercase().replace('.', "_"), self.suffix())
    }

    pub fn subject_patterns(&self, prefix: &AcpPrefix) -> Vec<String> {
        let p = prefix.as_str();
        match self {
            Self::Commands => vec![
                format!("{p}.v1.session.*.agent.prompt"),
                format!("{p}.v1.session.*.agent.cancel"),
                format!("{p}.v1.session.*.agent.load"),
                format!("{p}.v1.session.*.agent.set_mode"),
                format!("{p}.v1.session.*.agent.set_config_option"),
                format!("{p}.v1.session.*.agent.fork"),
                format!("{p}.v1.session.*.agent.resume"),
                format!("{p}.v1.session.*.agent.close"),
                format!("{p}.v1.session.*.agent.delete"),
                format!("{p}.v1.session.*.agent.set_title"),
                format!("{p}.v1.session.*.agent.status"),
                format!("{p}.v1.session.*.agent.unarchive"),
                format!("{p}.v1.session.*.agent.archive"),
            ],
            Self::Responses => vec![
                format!("{p}.v1.session.*.agent.response"),
                format!("{p}.v1.session.*.agent.ext.ready"),
                format!("{p}.v1.session.*.agent.cancelled"),
            ],
            // Only the client-directed notifications that must survive a NATS
            // restart. A stream that also captured the client requests
            // (`session/request_permission`, `fs/*`, `terminal/*`) would answer
            // each one with its publish acknowledgement before the client could
            // (ADR#0055: durable subtrees are wildcard-separable).
            Self::ClientOps => vec![
                format!("{p}.v1.session.*.client.session.update"),
                format!("{p}.v1.session.*.client.elicitation.complete"),
            ],
            Self::Global => vec![
                format!("{p}.v1.global.agent.initialize"),
                format!("{p}.v1.global.agent.authenticate"),
                format!("{p}.v1.global.agent.logout"),
                format!("{p}.v1.global.agent.session.new"),
            ],
            Self::GlobalExt => vec![format!("{p}.v1.global.agent.ext.>")],
        }
    }

    /// Consume-once streams are work queues, replayable ones keep their
    /// limits (ADR#0055). COMMANDS is consumed once, by the agent durable
    /// (ADR#0100).
    pub fn retention(&self) -> RetentionPolicy {
        match self {
            Self::Commands => RetentionPolicy::WorkQueue,
            Self::Responses | Self::ClientOps | Self::Global | Self::GlobalExt => RetentionPolicy::Limits,
        }
    }

    /// How long a stream keeps what it stores. `CLIENT_OPS` holds every
    /// streamed chunk of every turn, and only has to outlast an outage for its
    /// readers to catch up, so it keeps far less than the others.
    pub fn max_age(&self) -> Duration {
        match self {
            Self::ClientOps => CLIENT_OPS_MAX_AGE,
            Self::Commands | Self::Responses | Self::Global | Self::GlobalExt => DEFAULT_STREAM_MAX_AGE,
        }
    }

    pub fn config(&self, prefix: &AcpPrefix) -> Config {
        Config {
            name: self.stream_name(prefix),
            subjects: self.subject_patterns(prefix),
            storage: StorageType::File,
            retention: self.retention(),
            max_age: self.max_age(),
            discard: DiscardPolicy::Old,
            // The bridge sends global methods as core request/reply on these
            // subjects. A publish ack would answer the request before the agent.
            no_ack: matches!(self, Self::Global | Self::GlobalExt),
            ..Default::default()
        }
    }

    pub fn all_configs(prefix: &AcpPrefix) -> [Config; 5] {
        Self::ALL.map(|s| s.config(prefix))
    }
}

/// Stream names an upgraded deployment may still be carrying, for the prefix
/// it was provisioned under.
pub fn retired_stream_names(prefix: &AcpPrefix) -> Vec<String> {
    let root = prefix.as_str().to_uppercase().replace('.', "_");
    crate::constants::RETIRED_STREAM_SUFFIXES
        .iter()
        .map(|s| format!("{root}_{s}"))
        .collect()
}

impl std::fmt::Display for AcpStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.suffix())
    }
}

/// A subject knows which stream captures it (if any).
pub trait StreamAssignment {
    const STREAM: Option<AcpStream>;
}

#[cfg(test)]
mod tests;
