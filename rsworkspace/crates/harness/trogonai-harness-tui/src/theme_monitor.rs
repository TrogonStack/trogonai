//! Noticing that the terminal's theme changed while trogonai is running.
//!
//! A terminal that supports it sends an unsolicited report when its color
//! scheme changes, which says only "light" or "dark". trogonai wants the actual
//! background color, so a report is a reason to go ask for one, not an answer
//! in itself. Asking is two steps: a request the terminal always answers, so
//! there is a known point in the stream to measure against, and then the
//! background query whose reply is only trusted when it arrives between two
//! of those fences.
//!
//! Everything here shares the input stream with the keyboard, so, as in
//! [`crate::cursor_probe`], every byte that turns out not to be terminal
//! traffic has to reach the person untouched.

use core::time::Duration;

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;

use crate::color::Rgb;
pub use crate::constants::{BACKGROUND_RESPONSE_TIMEOUT, THEME_MONITOR_RESPONSE_IDLE_TIMEOUT as RESPONSE_IDLE_TIMEOUT};
use crate::constants::{
    DARK_RESPONSE, LIGHT_RESPONSE, OSC11_PREFIX, THEME_MONITOR_MAX_CANDIDATE_BYTES as MAX_CANDIDATE_BYTES, TRACE_SCOPE,
};
use crate::theme_protocol;

/// A theme change worth acting on, once it has settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ThemeUpdate {
    light: bool,
    rgb: Option<Rgb>,
}

impl ThemeUpdate {
    /// A settled theme, and the background color it was read from.
    #[must_use]
    pub const fn new(light: bool, rgb: Option<Rgb>) -> Self {
        Self { light, rgb }
    }

    /// Whether the terminal's background is light.
    #[must_use]
    pub const fn is_light(self) -> bool {
        self.light
    }

    /// The background color, when the terminal named one.
    #[must_use]
    pub const fn rgb(self) -> Option<Rgb> {
        self.rgb
    }
}

/// Bytes that turned out to be the person typing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForwardBytes {
    storage: [u8; MAX_CANDIDATE_BYTES + 1],
    len: usize,
}

impl Default for ForwardBytes {
    fn default() -> Self {
        Self {
            storage: [0; MAX_CANDIDATE_BYTES + 1],
            len: 0,
        }
    }
}

impl ForwardBytes {
    /// The bytes to hand on.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.storage[..self.len]
    }
}

/// What one byte of input turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedResult {
    /// Part of something that may still be terminal traffic.
    Pending,
    /// Terminal traffic, which the person never sees.
    Consumed,
    /// The person typing, to be handed on.
    Forward(ForwardBytes),
}

/// Something the monitor wants written to the terminal.
///
/// The sequences themselves are [`crate::terminal::THEME_RESPONSE_FENCE_QUERY`] and [`crate::terminal::THEME_BACKGROUND_QUERY`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QueryRequest {
    /// The request every terminal answers, used to mark a place in the
    /// stream.
    ResponseFence,
    /// The background color query.
    Background,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BackgroundQuery {
    deadline: Duration,
    background: Option<ThemeUpdate>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueryState {
    Idle,
    AwaitingResponseFence(Duration),
    BackgroundReady,
    AwaitingBackground(BackgroundQuery),
}

impl QueryState {
    const fn phase_name(self) -> &'static str {
        match self {
            QueryState::Idle => "idle",
            QueryState::AwaitingResponseFence(_) => "awaiting_response_fence",
            QueryState::BackgroundReady => "background_ready",
            QueryState::AwaitingBackground(_) => "awaiting_background",
        }
    }
}

/// What trogonai knows about the terminal's theme, and what it is waiting to hear.
#[derive(Debug, Clone)]
pub struct Monitor {
    enabled: bool,
    candidate: [u8; MAX_CANDIDATE_BYTES],
    candidate_len: usize,
    candidate_deadline: Duration,
    deferred: [u8; MAX_CANDIDATE_BYTES],
    deferred_start: usize,
    deferred_len: usize,
    deferred_input_in_flight: bool,
    query_state: QueryState,
    theme_dirty: bool,
    notification_light: Option<bool>,
    settled_update: Option<ThemeUpdate>,
}

impl Default for Monitor {
    fn default() -> Self {
        Self {
            enabled: false,
            candidate: [0; MAX_CANDIDATE_BYTES],
            candidate_len: 0,
            candidate_deadline: Duration::ZERO,
            deferred: [0; MAX_CANDIDATE_BYTES],
            deferred_start: 0,
            deferred_len: 0,
            deferred_input_in_flight: false,
            query_state: QueryState::Idle,
            theme_dirty: false,
            notification_light: None,
            settled_update: None,
        }
    }
}

impl Monitor {
    /// Whether terminal theme monitoring has been started.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Begins watching, once the terminal has been asked to send theme
    /// notifications.
    pub fn start(&mut self) {
        self.enabled = true;
    }

    /// Whether the monitor is holding bytes that have not reached the person
    /// yet.
    #[must_use]
    pub fn has_pending_input(&self) -> bool {
        self.candidate_len > 0 || self.deferred_start < self.deferred_len || self.deferred_input_in_flight
    }

    /// Whether input has to come through [`Monitor::feed`].
    #[must_use]
    pub fn owns_input(&self) -> bool {
        if !self.enabled {
            return false;
        }
        if self.has_pending_input() {
            return true;
        }
        matches!(
            self.query_state,
            QueryState::AwaitingResponseFence(_) | QueryState::AwaitingBackground(_)
        )
    }

    /// What one byte of input turned out to be.
    pub fn feed(&mut self, byte: u8, now: Duration, tracer: &Tracer) -> FeedResult {
        if !self.enabled {
            return forward_byte(byte);
        }
        if self.candidate_len == 0 && byte != 0x1b {
            return forward_byte(byte);
        }
        if self.candidate_len == 1 && byte == 0x1b {
            self.candidate_deadline = after(now, RESPONSE_IDLE_TIMEOUT);
            return forward_byte(byte);
        }
        if self.candidate_len == self.candidate.len() {
            return self.forward_candidate_with(byte);
        }

        self.candidate[self.candidate_len] = byte;
        self.candidate_len += 1;
        self.candidate_deadline = after(now, RESPONSE_IDLE_TIMEOUT);

        let candidate = self.candidate;
        let candidate = &candidate[..self.candidate_len];
        if candidate == DARK_RESPONSE {
            self.candidate_len = 0;
            self.queue_refresh(false, tracer);
            return FeedResult::Consumed;
        }
        if candidate == LIGHT_RESPONSE {
            self.candidate_len = 0;
            self.queue_refresh(true, tracer);
            return FeedResult::Consumed;
        }
        if DARK_RESPONSE.starts_with(candidate) || LIGHT_RESPONSE.starts_with(candidate) {
            return FeedResult::Pending;
        }

        match theme_protocol::classify_primary_device_attributes(candidate) {
            theme_protocol::ResponseStatus::Pending => return FeedResult::Pending,
            theme_protocol::ResponseStatus::Complete => {
                self.candidate_len = 0;
                self.candidate_deadline = Duration::ZERO;
                self.finish_response_fence(tracer);
                return FeedResult::Consumed;
            }
            theme_protocol::ResponseStatus::Invalid => {}
        }

        if OSC11_PREFIX.starts_with(candidate) {
            return FeedResult::Pending;
        }
        if candidate.starts_with(OSC11_PREFIX) {
            if !candidate.ends_with(b"\x07") && !candidate.ends_with(b"\x1b\\") {
                return FeedResult::Pending;
            }
            if let Some(background) = theme_protocol::parse_osc11_response(candidate) {
                self.candidate_len = 0;
                self.candidate_deadline = Duration::ZERO;
                if let QueryState::AwaitingBackground(query) = &mut self.query_state {
                    query.background = Some(ThemeUpdate::new(background.is_light(), Some(background.rgb())));
                }
                return FeedResult::Consumed;
            }
        }
        self.forward_candidate()
    }

    /// Gives up on whatever has taken too long: a half-arrived reply, or a
    /// whole query.
    pub fn poll(&mut self, now: Duration, tracer: &Tracer) {
        if self.candidate_len > 0 && now >= self.candidate_deadline {
            if self.candidate[..self.candidate_len].starts_with(OSC11_PREFIX) {
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "theme osc11 candidate dropped bytes={} reason=osc11_idle_timeout",
                    self.candidate_len
                );
                self.candidate_len = 0;
                self.candidate_deadline = Duration::ZERO;
            } else {
                self.defer_candidate();
            }
        }

        let query_deadline = match self.query_state {
            QueryState::AwaitingResponseFence(deadline) => deadline,
            QueryState::AwaitingBackground(query) => query.deadline,
            QueryState::Idle | QueryState::BackgroundReady => return,
        };
        if now >= query_deadline {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "theme_query_timeout phase={}",
                self.query_state.phase_name()
            );
            self.settle_notification_fallback();
        }
    }

    /// The next thing to write to the terminal, if it is time to write one.
    pub fn take_query_request(&mut self, now: Duration) -> Option<QueryRequest> {
        match self.query_state {
            QueryState::Idle => {
                if !self.theme_dirty {
                    return None;
                }
                self.query_state = QueryState::AwaitingResponseFence(after(now, BACKGROUND_RESPONSE_TIMEOUT));
                Some(QueryRequest::ResponseFence)
            }
            QueryState::BackgroundReady => {
                self.theme_dirty = false;
                self.query_state = QueryState::AwaitingBackground(BackgroundQuery {
                    deadline: after(now, BACKGROUND_RESPONSE_TIMEOUT),
                    background: None,
                });
                Some(QueryRequest::Background)
            }
            QueryState::AwaitingResponseFence(_) | QueryState::AwaitingBackground(_) => None,
        }
    }

    /// Reports that the query could not be written, so the monitor stops
    /// waiting for a reply to something the terminal never received.
    pub fn fail_query(&mut self) {
        if self.query_state == QueryState::Idle {
            return;
        }
        self.settle_notification_fallback();
    }

    /// The settled theme change, once there is one, and only once.
    pub fn take_settled_update(&mut self) -> Option<ThemeUpdate> {
        self.settled_update.take()
    }

    /// The next byte the monitor held back.
    pub fn take_deferred_byte(&mut self) -> Option<u8> {
        debug_assert!(!self.deferred_input_in_flight);
        if self.deferred_start >= self.deferred_len {
            return None;
        }
        let byte = self.deferred[self.deferred_start];
        self.deferred_start += 1;
        if self.deferred_start == self.deferred_len {
            self.deferred_start = 0;
            self.deferred_len = 0;
        }
        self.deferred_input_in_flight = true;
        Some(byte)
    }

    /// Marks the byte last taken as delivered, and says whether one was
    /// outstanding.
    pub fn consume_deferred_input_dispatch(&mut self) -> bool {
        let in_flight = self.deferred_input_in_flight;
        self.deferred_input_in_flight = false;
        in_flight
    }

    fn queue_refresh(&mut self, light: bool, tracer: &Tracer) {
        if self.settled_update.is_some() {
            trace_log!(tracer, TRACE_SCOPE, "theme_update_dropped reason=newer_notification");
            self.settled_update = None;
        }
        self.notification_light = Some(light);
        self.theme_dirty = true;
    }

    fn finish_response_fence(&mut self, tracer: &Tracer) {
        match self.query_state {
            QueryState::AwaitingResponseFence(_) => {
                self.query_state = QueryState::BackgroundReady;
            }
            QueryState::AwaitingBackground(query) => {
                let Some(update) = query.background else {
                    return;
                };
                self.query_state = QueryState::Idle;
                if self.theme_dirty {
                    trace_log!(tracer, TRACE_SCOPE, "theme_sample_dropped reason=newer_notification");
                    return;
                }
                self.notification_light = None;
                self.settled_update = Some(update);
            }
            QueryState::Idle | QueryState::BackgroundReady => {}
        }
    }

    /// Settles on what the notification itself said, for a query the terminal
    /// never answered.
    ///
    /// A notification carries light or dark without a background color, which is worth showing
    /// the person when the fenced sample that would have carried the color fails to arrive;
    /// asking again would only leave the theme the person can see disagreeing with the theme trogonai
    /// paints for as long as the terminal keeps not answering.
    fn settle_notification_fallback(&mut self) {
        self.query_state = QueryState::Idle;
        self.theme_dirty = false;
        let Some(light) = self.notification_light.take() else {
            return;
        };
        self.settled_update = Some(ThemeUpdate::new(light, None));
    }

    fn defer_candidate(&mut self) {
        if self.candidate_len == 0 {
            return;
        }
        debug_assert_eq!(self.deferred_start, self.deferred_len);
        let candidate = self.candidate;
        self.deferred[..self.candidate_len].copy_from_slice(&candidate[..self.candidate_len]);
        self.deferred_start = 0;
        self.deferred_len = self.candidate_len;
        self.candidate_len = 0;
        self.candidate_deadline = Duration::ZERO;
    }

    fn forward_candidate(&mut self) -> FeedResult {
        let mut forwarded = ForwardBytes::default();
        forwarded.storage[..self.candidate_len].copy_from_slice(&self.candidate[..self.candidate_len]);
        forwarded.len = self.candidate_len;
        self.candidate_len = 0;
        self.candidate_deadline = Duration::ZERO;
        FeedResult::Forward(forwarded)
    }

    fn forward_candidate_with(&mut self, byte: u8) -> FeedResult {
        let FeedResult::Forward(mut forwarded) = self.forward_candidate() else {
            unreachable!("forwarding a candidate forwards it");
        };
        forwarded.storage[forwarded.len] = byte;
        forwarded.len += 1;
        FeedResult::Forward(forwarded)
    }
}

fn after(now: Duration, delay: Duration) -> Duration {
    now.saturating_add(delay)
}

fn forward_byte(byte: u8) -> FeedResult {
    let mut forwarded = ForwardBytes::default();
    forwarded.storage[0] = byte;
    forwarded.len = 1;
    FeedResult::Forward(forwarded)
}

#[cfg(test)]
#[path = "theme_monitor_tests.rs"]
mod tests;
