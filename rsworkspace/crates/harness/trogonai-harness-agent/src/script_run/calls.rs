//! The calls a program has open, and the order they may run in.
//!
//! A program may ask for many calls before it waits for any. Those that only
//! read run side by side. A change waits until every built-in the program
//! asked for earlier is done, and everything asked for later waits for it, so
//! a second edit is prepared against the first one's result and no read sees a
//! file from before an edit the program had already asked for. That is one
//! change at a time for the whole program rather than for each file: a rename
//! and a copy touch two paths, and two spellings can name one file.

use std::collections::VecDeque;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::Poll;

use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;

use super::Finished;

/// A call the program is not waiting on alone: started here, answered when
/// the program can only wait.
pub(super) type RunningCall<'r> = Pin<Box<dyn Future<Output = Finished> + 'r>>;

/// Which calls a call may run beside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lane {
    /// Any: it touches no file this program can also reach another way.
    Free,
    /// Every call but a change.
    Read,
    /// No other built-in.
    Change,
}

/// What was still open when a program ended.
pub(super) struct Abandoned {
    /// Every call the program never read the answer of.
    pub(super) calls: usize,
    /// Those of them that would have changed something and never began.
    pub(super) changes: usize,
}

#[derive(Default)]
pub(super) struct OpenCalls<'r> {
    running: FuturesUnordered<RunningCall<'r>>,
    /// The change being made now, apart from the rest so it can be seen
    /// through to its end when they are dropped.
    change: Option<RunningCall<'r>>,
    /// Built-ins something else is in the way of, in the order the program asked.
    waiting: VecDeque<(Lane, RunningCall<'r>)>,
    /// How many of `running` only read.
    reads: usize,
    /// Calls that finished while another was waited for.
    finished: VecDeque<Finished>,
}

impl<'r> OpenCalls<'r> {
    /// Opens `call`, which runs as soon as `lane` lets it.
    pub(super) fn open(&mut self, lane: Lane, call: RunningCall<'r>) {
        match lane {
            Lane::Free => self.running.push(call),
            Lane::Read | Lane::Change => {
                self.waiting.push_back((lane, call));
                // At once when nothing is in its way, so calls that may overlap
                // are begun in the order the program asked for them.
                self.start_waiting();
            }
        }
    }

    /// The first open call to finish, or `None` when none is open.
    pub(super) async fn next(&mut self) -> Option<Finished> {
        match self.finished.pop_front() {
            Some(done) => Some(done),
            None => self.run().await,
        }
    }

    /// The call asked for `ordinal`th, once it finishes. Any that finish
    /// before it are kept for [`Self::next`].
    pub(super) async fn finish(&mut self, ordinal: u32) -> Option<Finished> {
        loop {
            let done = self.run().await?;
            if done.ordinal == ordinal {
                return Some(done);
            }
            self.finished.push_back(done);
        }
    }

    /// Drops every open call, except a change that has begun when `began` says
    /// one has: that one is seen through, because dropping it would not undo
    /// it and would leave nobody knowing whether it was made.
    pub(super) async fn abandon(mut self, began: impl FnOnce() -> bool) -> Abandoned {
        let calls = self.running.len() + self.waiting.len() + self.finished.len() + usize::from(self.change.is_some());
        let mut changes = self.waiting.iter().filter(|(lane, _)| *lane == Lane::Change).count();
        self.running.clear();
        self.waiting.clear();
        if let Some(change) = self.change.take() {
            if began() {
                change.await;
            } else {
                changes += 1;
            }
        }
        Abandoned { calls, changes }
    }

    async fn run(&mut self) -> Option<Finished> {
        self.start_waiting();
        let done = poll_fn(|task| {
            if let Some(change) = &mut self.change
                && let Poll::Ready(done) = change.as_mut().poll(task)
            {
                self.change = None;
                return Poll::Ready(Some(done));
            }
            match self.running.poll_next_unpin(task) {
                Poll::Ready(None) if self.change.is_some() => Poll::Pending,
                other => other,
            }
        })
        .await?;
        if done.lane == Lane::Read {
            self.reads -= 1;
        }
        Some(done)
    }

    /// Starts every waiting built-in whose turn has come.
    fn start_waiting(&mut self) {
        while self.change.is_none() {
            let starts = match self.waiting.front() {
                Some((Lane::Change, _)) => self.reads == 0,
                Some(_) => true,
                None => false,
            };
            let Some((lane, call)) = starts.then(|| self.waiting.pop_front()).flatten() else {
                return;
            };
            if lane == Lane::Change {
                self.change = Some(call);
            } else {
                self.reads += 1;
                self.running.push(call);
            }
        }
    }
}

#[cfg(test)]
mod tests;
