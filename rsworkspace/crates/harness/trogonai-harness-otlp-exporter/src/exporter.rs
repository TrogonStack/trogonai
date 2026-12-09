//! What the exporter remembers between calls, and what each call sends.
//!
//! No clock and no network here: the guest passes the time in and sends the
//! request bodies this returns, so the whole of it runs in native tests.

pub use crate::constants::{EVENTS_PER_REQUEST, OPEN_TURNS, SPANS_PER_REQUEST};
use crate::logs::{self, Event};
use crate::metrics::Metrics;
use crate::model::{Record, TurnStarted};
use crate::otlp::Attribute;
use crate::spans::{self, Span};

/// Where and how to export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// The traces URL, when spans are exported.
    pub traces_endpoint: Option<Endpoint>,
    /// The metrics URL, when metrics are exported.
    pub metrics_endpoint: Option<Endpoint>,
    /// The logs URL, when events are exported.
    pub logs_endpoint: Option<Endpoint>,
    /// Extra request headers.
    pub headers: Vec<(String, String)>,
    /// The longest one export may take, retries included, in milliseconds.
    pub timeout_millis: u32,
    /// Identifies the process to the backend.
    pub resource: Vec<(String, String)>,
    /// The agent's name.
    pub agent_name: String,
}

/// An OTLP endpoint, split the way `wasi:http` wants it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// Whether it is `https`.
    pub secure: bool,
    /// Host and optional port.
    pub authority: String,
    /// Path and optional query, starting with `/`.
    pub path: String,
}

impl Endpoint {
    /// Reads an absolute `http` or `https` URL.
    ///
    /// # Errors
    ///
    /// The URL when it is not one.
    pub fn parse(url: &str) -> Result<Self, String> {
        let (secure, rest) = if let Some(rest) = url.strip_prefix("https://") {
            (true, rest)
        } else if let Some(rest) = url.strip_prefix("http://") {
            (false, rest)
        } else {
            return Err(url.to_owned());
        };
        let (authority, path) = rest.find('/').map_or((rest, "/"), |at| rest.split_at(at));
        if authority.is_empty()
            || authority.contains('@')
            || authority
                .bytes()
                .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
            || path.contains('#')
        {
            return Err(url.to_owned());
        }
        Ok(Self {
            secure,
            authority: authority.to_owned(),
            path: path.to_owned(),
        })
    }
}

/// What one call has to send.
#[derive(Debug, Default)]
pub struct Outgoing {
    /// Trace request bodies, each holding at most [`SPANS_PER_REQUEST`] spans,
    /// with how many spans each holds.
    pub traces: Vec<(Vec<u8>, u32)>,
    /// The metrics request body, with how many points it holds.
    pub metrics: Option<(Vec<u8>, u32)>,
    /// Logs request bodies, each holding at most [`EVENTS_PER_REQUEST`]
    /// events, with how many each holds.
    pub logs: Vec<(Vec<u8>, u32)>,
}

/// The exporter's memory: configuration, open turns and the counts so far.
#[derive(Debug)]
pub struct Exporter {
    config: Config,
    resource: Vec<Attribute>,
    open_turns: Vec<TurnStarted>,
    metrics: Metrics,
    started_at: u64,
    /// Whether the counts changed since the collector last accepted them.
    unsent: bool,
}

impl Exporter {
    /// Starts counting at `now`, in Unix nanoseconds.
    #[must_use]
    pub fn new(config: Config, now: u64) -> Self {
        let resource = resource_attributes(&config);
        Self {
            config,
            resource,
            open_turns: Vec::new(),
            metrics: Metrics::new(),
            started_at: now,
            unsent: false,
        }
    }

    /// Replaces the configuration, keeping what was counted.
    pub fn reconfigure(&mut self, config: Config) {
        self.resource = resource_attributes(&config);
        self.config = config;
    }

    /// The configuration in force.
    #[must_use]
    pub const fn config(&self) -> &Config {
        &self.config
    }

    /// Takes a batch, returning what to send as of `now`.
    pub fn take(&mut self, batch: Vec<Record>, now: u64) -> Outgoing {
        let agent = self.config.agent_name.clone();
        let mut finished = Vec::new();
        let mut events = Vec::new();
        for record in batch {
            match record {
                Record::TurnStarted(started) => self.open(started),
                Record::TurnFinished(turn) => {
                    let at = self
                        .open_turns
                        .iter()
                        .position(|open| open.span.context.span_id == turn.span.context.span_id);
                    let opened = at.map(|at| self.open_turns.remove(at));
                    self.metrics.turn(&turn, &agent);
                    self.unsent = true;
                    finished.push(spans::turn(&turn, opened.as_ref(), &agent));
                }
                Record::ModelCall(call) => {
                    self.metrics.model_call(&call);
                    self.unsent = true;
                    finished.push(spans::model_call(&call));
                    events.extend(logs::first_output(&call));
                }
                Record::ToolCall(call) => {
                    self.metrics.tool_call(&call);
                    self.unsent = true;
                    finished.push(spans::tool_call(&call));
                }
                Record::NetworkCall(call) => {
                    self.metrics.network_call(&call);
                    finished.push(spans::network_call(&call));
                }
                Record::ContextRule(rule) => events.push(logs::context_rule(&rule)),
            }
        }
        logs::distinguish(&mut events);
        // Every send carries the metrics, changed or not: a cumulative series
        // with no new point goes stale in a Prometheus-style backend.
        self.outgoing(&finished, &events, now, true)
    }

    /// Notes that the collector accepted the metrics as they now stand.
    pub fn metrics_accepted(&mut self) {
        self.unsent = false;
    }

    /// Closes every open turn as abandoned and returns the last of everything.
    ///
    /// The metrics go only if they changed since the collector last accepted
    /// them: the last send before shutdown usually carried them already, and
    /// a second identical point a moment later is only a wasted request.
    pub fn close(&mut self, now: u64) -> Outgoing {
        let agent = self.config.agent_name.clone();
        let abandoned: Vec<Span> = std::mem::take(&mut self.open_turns)
            .iter()
            .map(|opened| spans::abandoned_turn(opened, now, &agent))
            .collect();
        self.outgoing(&abandoned, &[], now, self.unsent)
    }

    fn open(&mut self, started: TurnStarted) {
        if self.open_turns.len() >= OPEN_TURNS {
            self.open_turns.remove(0);
        }
        self.open_turns.push(started);
    }

    fn outgoing(&self, finished: &[Span], events: &[Event], now: u64, with_metrics: bool) -> Outgoing {
        let traces = if self.config.traces_endpoint.is_some() {
            chunked(finished, SPANS_PER_REQUEST, |chunk| {
                spans::request(&self.resource, chunk)
            })
        } else {
            Vec::new()
        };
        let metrics = if with_metrics && self.config.metrics_endpoint.is_some() {
            self.metrics.request(&self.resource, self.started_at, now).map(|body| {
                let points = u32::try_from(self.metrics.points()).unwrap_or(u32::MAX);
                (body, points)
            })
        } else {
            None
        };
        let logs = if self.config.logs_endpoint.is_some() {
            chunked(events, EVENTS_PER_REQUEST, |chunk| logs::request(&self.resource, chunk))
        } else {
            Vec::new()
        };
        Outgoing { traces, metrics, logs }
    }
}

/// `items` encoded `per` at a time, each body with how many items it holds.
fn chunked<T>(items: &[T], per: usize, encode: impl Fn(&[T]) -> Vec<u8>) -> Vec<(Vec<u8>, u32)> {
    items
        .chunks(per)
        .map(|chunk| (encode(chunk), u32::try_from(chunk.len()).unwrap_or(u32::MAX)))
        .collect()
}

fn resource_attributes(config: &Config) -> Vec<Attribute> {
    config
        .resource
        .iter()
        .map(|(key, value)| Attribute::str(key, value.clone()))
        .collect()
}

#[cfg(test)]
mod tests;
