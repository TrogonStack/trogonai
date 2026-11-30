//! A reply shown while the agent is still writing it.
//!
//! Without it a long turn shows a typing indicator for minutes and then a wall
//! of text. Instead, every so often the text so far is put in front of the
//! user: the first chunk is sent, then edited as it grows, and once a chunk is
//! full the next one is sent beside it. Showing is convergent, not
//! incremental: each call brings the messages up to the text it is given, so a
//! failed or skipped edit is simply corrected by the next one. Within one
//! prompt the text only grows, so the last call, with the finished reply,
//! leaves what a reply sent in one go would have; a reply that restarts (a
//! repaired session answering afresh) can leave earlier chunks it no longer
//! fills, since a message can be edited but not taken back.

#[cfg(test)]
mod tests;

use std::future::Future;
use std::time::Duration;

use tracing::warn;

use crate::buffered_render_client::{BufferedRenderClient, Progress, has_text};
use crate::outbound::EditText;

/// A timer whose first tick is one period from now rather than at once, and
/// which, when a tick is late, waits the full period again instead of firing
/// to catch up.
pub(crate) fn interval_after(period: Duration) -> tokio::time::Interval {
    let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval
}

/// The messages a reply occupies so far, each with the text it shows.
pub(crate) struct LiveReply<M> {
    shown: Vec<(M, String)>,
    /// The whole reply as last asked to be shown, which a closing note is
    /// appended to. Recorded before showing, so a note after a show that failed
    /// part way closes that text rather than rewinding chunks it already
    /// updated.
    text: String,
}

impl<M> LiveReply<M> {
    pub(crate) fn new() -> Self {
        Self {
            shown: Vec::new(),
            text: String::new(),
        }
    }

    /// Run `prompt` to its end, showing what `session` has written so far
    /// every [`EditText::edit_interval`] meanwhile. A prompt that ends inside
    /// one interval shows nothing here, and a zero interval never shows
    /// mid-turn at all.
    ///
    /// An update runs to its end before the prompt is polled again, so a
    /// message is never sent without the reply learning which. The prompt
    /// loses nothing by waiting: its answer is queued for it, and so is a
    /// `/new` raised meanwhile.
    pub(crate) async fn follow<F, T, O>(
        &mut self,
        prompt: F,
        renderer: &BufferedRenderClient,
        session: &str,
        outbound: &O,
        to: T,
    ) -> F::Output
    where
        F: Future,
        T: Copy,
        O: EditText<T, Message = M>,
    {
        let every = outbound.edit_interval();
        if every.is_zero() {
            return prompt.await;
        }
        tokio::pin!(prompt);
        let mut ticks = interval_after(every);
        loop {
            tokio::select! {
                output = &mut prompt => return output,
                _ = ticks.tick() => {
                    if let Some(progress) = renderer.snapshot(session)
                        && let Err(e) = self.show_progress(outbound, to, &progress).await
                    {
                        warn!(error = %e, session, "Failed to show the reply so far; the next update corrects it");
                    }
                }
            }
        }
    }

    /// Close a reply that will not be finished, so what was shown of it does
    /// not read as the whole answer. Best effort: nothing is shown, nothing is
    /// marked, and a failure is only logged.
    pub(crate) async fn mark<T, O>(&mut self, outbound: &O, to: T, note: &str)
    where
        T: Copy,
        O: EditText<T, Message = M>,
    {
        if self.is_empty() {
            return;
        }
        let closed = format!("{}{note}", self.text);
        if let Err(e) = self.show(outbound, to, &closed).await {
            warn!(error = %e, "Failed to mark a partial reply as unfinished");
        }
    }

    /// Take the status line out from under the text showing, before a retry
    /// whose answer may be too short to reach the chunk the line is in. A line
    /// showing alone stays: it is in the first chunk, which anything shown next
    /// replaces. Best effort, like [`mark`](Self::mark).
    pub(crate) async fn drop_status<T, O>(&mut self, outbound: &O, to: T)
    where
        T: Copy,
        O: EditText<T, Message = M>,
    {
        if self.is_empty() || !has_text(&self.text) {
            return;
        }
        let text = self.text.clone();
        if let Err(e) = self.show(outbound, to, &text).await {
            warn!(error = %e, "Failed to take the status line off a partial reply");
        }
    }

    /// Whether anything of the reply has reached the user yet.
    pub(crate) fn is_empty(&self) -> bool {
        self.shown.is_empty()
    }

    /// Show a turn under way: its text, and below it the status line, but
    /// only where the line fits in the messages the text itself fills. A line
    /// that would spill past them is left out, since a message can be edited
    /// but not taken back, and would be left saying the agent is working long
    /// after it stopped. That goes for a message an earlier attempt left there
    /// too: the finished text may never reach it. What is remembered, for a
    /// closing note, is the text alone.
    pub(crate) async fn show_progress<T, O>(&mut self, outbound: &O, to: T, progress: &Progress) -> Result<(), O::Error>
    where
        T: Copy,
        O: EditText<T, Message = M>,
    {
        let shown = match &progress.status {
            Some(status) => {
                let with_status = if has_text(&progress.text) {
                    format!("{}\n\n{status}", progress.text.trim_end())
                } else {
                    status.clone()
                };
                let room = outbound.chunks(&progress.text).len().max(1);
                if outbound.chunks(&with_status).len() <= room {
                    with_status
                } else {
                    progress.text.clone()
                }
            }
            None => progress.text.clone(),
        };
        let result = self.show(outbound, to, &shown).await;
        progress.text.clone_into(&mut self.text);
        result
    }

    /// Bring what the user sees up to `text`: chunks already showing it are
    /// left alone, chunks that changed are edited, and chunks that are new are
    /// sent. Stops at the first failure, leaving everything before it shown.
    pub(crate) async fn show<T, O>(&mut self, outbound: &O, to: T, text: &str) -> Result<(), O::Error>
    where
        T: Copy,
        O: EditText<T, Message = M>,
    {
        text.clone_into(&mut self.text);
        for (index, chunk) in outbound.chunks(text).into_iter().enumerate() {
            match self.shown.get_mut(index) {
                Some((_, shown)) if shown == chunk => {}
                Some((sent, shown)) => {
                    outbound.edit_text(to, sent, chunk).await?;
                    chunk.clone_into(shown);
                }
                None => {
                    let sent = outbound.send_text(to, chunk).await?;
                    self.shown.push((sent, chunk.to_string()));
                }
            }
        }
        Ok(())
    }
}
