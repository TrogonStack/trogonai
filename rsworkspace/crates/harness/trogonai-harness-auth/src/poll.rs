//! Waiting for a person to finish signing in somewhere else.

use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_host::{CancelToken, Clock, Timer, UrlOpener};
use trogonai_harness_types::UnixMillis;

use crate::oauth::{
    DeviceAuthorization, Metadata, OAuthError, PollResult, TokenSet, expiry_timestamp, now_on, poll_device_token,
};
use crate::transport::OAuthTransport;

mod constants;
use constants::{MAX_POLL_INTERVAL_MS, POLL_WAIT_SLICE, SLOW_DOWN_STEP_MS};
pub use constants::{POLL_REQUEST_TIMEOUT, WAITING_MESSAGE, WAITING_MESSAGE_WITH_BROWSER};

/// Why waiting for a sign-in ended without a grant.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PollError {
    /// The device code ran out before the person finished.
    #[error("signing in timed out")]
    TimedOut,
    /// Somebody asked for the sign-in to stop.
    #[error("signing in was cancelled")]
    Cancelled,
    /// The issuer answered something the flow cannot act on.
    #[error(transparent)]
    OAuth(#[from] OAuthError),
}

/// How long to wait between polls, from what the issuer asked for.
fn poll_interval(interval_seconds: i64) -> Result<Duration, OAuthError> {
    let seconds = interval_seconds.max(1);
    let millis = seconds.checked_mul(1_000).ok_or(OAuthError::InvalidResponse)?;
    let millis = u64::try_from(millis).map_err(|_| OAuthError::InvalidResponse)?;
    if millis > MAX_POLL_INTERVAL_MS {
        return Err(OAuthError::InvalidResponse);
    }
    Ok(Duration::from_millis(millis))
}

/// When the next poll is due, and when to give up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollSchedule {
    /// The moment the device code stops being worth asking about.
    expires_at: UnixMillis,
    /// How long to leave between polls.
    interval: Duration,
    /// The moment the next poll is due.
    next_poll_at: UnixMillis,
}

impl PollSchedule {
    /// The schedule an issuer's device authorization asks for.
    ///
    /// # Errors
    ///
    /// Refuses a response whose lifetime or interval cannot be waited out.
    pub fn starting(now: UnixMillis, device: &DeviceAuthorization) -> Result<Self, OAuthError> {
        Ok(Self {
            expires_at: expiry_timestamp(now, device.expires_in_seconds)?,
            interval: poll_interval(device.interval_seconds)?,
            next_poll_at: now,
        })
    }

    /// Whether the device code has run out.
    #[must_use]
    pub const fn has_expired(&self, now: UnixMillis) -> bool {
        now.as_millis() >= self.expires_at.as_millis()
    }

    /// Whether the next poll is not due yet.
    #[must_use]
    pub const fn is_too_soon(&self, now: UnixMillis) -> bool {
        now.as_millis() < self.next_poll_at.as_millis()
    }

    /// How long is left before the next poll is due.
    #[must_use]
    pub fn wait_from(&self, now: UnixMillis) -> Duration {
        self.next_poll_at.since(now).unwrap_or(Duration::ZERO)
    }

    /// Puts the next poll one interval out from here.
    fn schedule_next(&mut self, now: UnixMillis) -> Result<(), OAuthError> {
        self.next_poll_at = now.plus(self.interval).ok_or(OAuthError::InvalidResponse)?;
        Ok(())
    }

    /// Leaves five seconds more between polls, as the issuer asked.
    fn slow_down(&mut self) -> Result<(), OAuthError> {
        let millis = u64::try_from(self.interval.as_millis())
            .map_err(|_| OAuthError::InvalidResponse)?
            .checked_add(SLOW_DOWN_STEP_MS)
            .ok_or(OAuthError::InvalidResponse)?;
        if millis > MAX_POLL_INTERVAL_MS {
            return Err(OAuthError::InvalidResponse);
        }
        self.interval = Duration::from_millis(millis);
        Ok(())
    }
}

/// What one turn of the poll loop came to.
#[derive(Debug)]
pub enum PollStep {
    /// Nothing yet; the loop waits and asks again.
    Waiting,
    /// The person finished, and this is the grant.
    Succeeded(TokenSet),
}

/// The one device authorization being waited on.
///
/// The five things a poll request is made of never vary between polls and are
/// never chosen apart from one another, so they travel as one value rather than
/// as five parameters repeated at every rung of the ladder.
#[derive(Clone, Copy)]
pub struct DevicePoll<'a> {
    /// Where the request goes out.
    pub transport: &'a dyn OAuthTransport,
    /// The issuer's endpoints.
    pub metadata: &'a Metadata,
    /// Which client is asking.
    pub client_id: &'a str,
    /// What the issuer handed back when the flow started.
    pub device: &'a DeviceAuthorization,
    /// How long one request may take.
    pub request_timeout: Duration,
}

impl<'a> DevicePoll<'a> {
    /// A poll of this authorization, with the timeout the flow normally uses.
    #[must_use]
    pub const fn of(
        transport: &'a dyn OAuthTransport,
        metadata: &'a Metadata,
        client_id: &'a str,
        device: &'a DeviceAuthorization,
    ) -> Self {
        Self {
            transport,
            metadata,
            client_id,
            device,
            request_timeout: POLL_REQUEST_TIMEOUT,
        }
    }
}

/// Whoever can tell that the person pressed Enter to open the page.
///
/// That is a terminal doing terminal things, so it stays outside: what the loop needs to know
/// is only whether the person asked within the slice it was going to wait anyway.
#[async_trait]
pub trait BrowserRequest: Send + Sync {
    /// Waits out one slice, answering whether the person asked for the browser.
    async fn asked_within(&self, slice: Duration) -> bool;
}

/// The offer to open the verification page, and whether it has been taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserPrompt {
    /// The page the person is being sent to.
    url: String,
    /// Whether pressing Enter does anything here.
    enabled: bool,
    /// Whether the page has already been opened once.
    opened: bool,
}

impl BrowserPrompt {
    /// The offer, on a host where it can be made or on one where it cannot.
    #[must_use]
    pub fn new(url: impl Into<String>, enabled: bool) -> Self {
        Self {
            url: url.into(),
            enabled,
            opened: false,
        }
    }

    /// The page the person is being sent to.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// What the person is told while the poll waits.
    #[must_use]
    pub const fn waiting_message(&self) -> &'static str {
        if self.enabled {
            WAITING_MESSAGE_WITH_BROWSER
        } else {
            WAITING_MESSAGE
        }
    }

    /// Whether a keypress during the wait would still open anything.
    #[must_use]
    pub const fn awaits_a_request(&self) -> bool {
        self.enabled && !self.opened
    }

    /// Records that the page has been opened, so the offer is not made twice.
    pub const fn mark_opened(&mut self) {
        self.opened = true;
    }
}

/// Whether pressing Enter can be offered as a way to open the page.
#[must_use]
pub const fn browser_open_is_offered(no_open_browser: bool, stdin_is_tty: bool, native_url_open: bool) -> bool {
    !no_open_browser && stdin_is_tty && native_url_open
}

/// The host seams the loop waits and gives up through.
#[derive(Clone, Copy)]
pub struct PollSeams<'a> {
    /// What time it is.
    pub clock: &'a dyn Clock,
    /// How the loop gives up the thread between polls.
    pub timer: &'a dyn Timer,
    /// How somebody says stop.
    pub cancel: &'a CancelToken,
    /// How the person asks for the page to be opened.
    pub browser: &'a dyn BrowserRequest,
    /// How the page is opened.
    pub opener: &'a dyn UrlOpener,
}

/// Waits until the person finishes signing in, and hands back the grant.
///
/// # Errors
///
/// Reports the device code running out, somebody cancelling, and anything the
/// issuer said that the flow cannot act on.
pub async fn poll_for_token(
    poll: &DevicePoll<'_>,
    prompt: &mut BrowserPrompt,
    seams: &PollSeams<'_>,
) -> Result<TokenSet, PollError> {
    let mut schedule = PollSchedule::starting(now_on(seams.clock), poll.device)?;
    loop {
        match poll_token_step(poll, seams.clock, seams.cancel, &mut schedule).await? {
            PollStep::Succeeded(token) => return Ok(token),
            PollStep::Waiting => {
                let wait = schedule.wait_from(now_on(seams.clock));
                if !wait.is_zero() {
                    wait_between_polls(prompt, seams, wait).await?;
                }
            }
        }
    }
}

/// Asks the issuer once, when a poll is due.
///
/// # Errors
///
/// Reports the device code running out, somebody cancelling, and anything the
/// issuer said that the flow cannot act on.
pub async fn poll_token_step(
    poll: &DevicePoll<'_>,
    clock: &dyn Clock,
    cancel: &CancelToken,
    schedule: &mut PollSchedule,
) -> Result<PollStep, PollError> {
    let now = now_on(clock);
    if schedule.has_expired(now) {
        return Err(PollError::TimedOut);
    }
    if cancel.is_cancelled() {
        return Err(PollError::Cancelled);
    }
    if schedule.is_too_soon(now) {
        return Ok(PollStep::Waiting);
    }

    match poll_device_token(
        poll.transport,
        poll.metadata,
        poll.client_id,
        &poll.device.device_code,
        poll.request_timeout,
    )
    .await?
    {
        PollResult::Success(token) => {
            if cancel.is_cancelled() {
                drop(token);
                return Err(PollError::Cancelled);
            }
            return Ok(PollStep::Succeeded(token));
        }
        PollResult::Pending => {}
        PollResult::SlowDown => schedule.slow_down()?,
    }
    schedule.schedule_next(now_on(clock))?;
    Ok(PollStep::Waiting)
}

/// Waits out the gap before the next poll, in slices somebody can interrupt.
async fn wait_between_polls(
    prompt: &mut BrowserPrompt,
    seams: &PollSeams<'_>,
    interval: Duration,
) -> Result<(), PollError> {
    let mut remaining = interval;
    while !remaining.is_zero() {
        if seams.cancel.is_cancelled() {
            return Err(PollError::Cancelled);
        }
        let slice = remaining.min(POLL_WAIT_SLICE);
        if prompt.awaits_a_request() {
            if seams.browser.asked_within(slice).await {
                prompt.mark_opened();
                seams.opener.open(prompt.url()).await;
            }
        } else {
            seams.timer.sleep(slice).await;
        }
        remaining -= slice;
    }
    if seams.cancel.is_cancelled() {
        return Err(PollError::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
