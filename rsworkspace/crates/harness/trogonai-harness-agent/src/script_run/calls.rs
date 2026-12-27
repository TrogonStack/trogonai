//! The calls a program has open, and the order they may run in.
//!
//! A program may ask for many calls before it waits for any. Those that only
//! read run side by side. A change waits until every built-in the program
//! asked for earlier is done, and everything asked for later waits for it, so
//! a second edit is prepared against the first one's result and no read sees a
//! file from before an edit the program had already asked for. That is one
//! change at a time for the whole program rather than for each file: a rename
//! and a copy touch two paths, and two spellings can name one file. A command
//! is a change too, and could touch any file, so a test run sees the edit asked
//! for before it, and two commands asked for together run one after the other.
//!
//! Time the program waits on nothing but a command is kept apart, because a
//! command has a limit of its own.

use std::collections::VecDeque;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;
use trogonai_harness_host::Clock;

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
    /// No other built-in: it changes a file.
    Change,
    /// No other built-in: it runs a command.
    Command,
}

impl Lane {
    /// Whether it may leave something different behind.
    pub(super) const fn is_change(self) -> bool {
        matches!(self, Self::Change | Self::Command)
    }
}

/// What was still open when a program ended.
pub(super) struct Abandoned {
    /// Every call the program never read the answer of.
    pub(super) calls: usize,
    /// Those of them that would have changed a file and never began.
    pub(super) changes: usize,
    /// Those of them that would have run a command and never began.
    pub(super) commands: usize,
}

#[derive(Default)]
pub(super) struct OpenCalls<'r> {
    running: FuturesUnordered<RunningCall<'r>>,
    /// The change being made now, apart from the rest so it can be seen
    /// through to its end when they are dropped.
    change: Option<(Lane, RunningCall<'r>)>,
    /// Built-ins something else is in the way of, in the order the program asked.
    waiting: VecDeque<(Lane, RunningCall<'r>)>,
    /// How many of `running` only read.
    reads: usize,
    /// Calls that finished while another was waited for.
    finished: VecDeque<Finished>,
    /// What times the waiting.
    clock: Option<&'r dyn Clock>,
    /// How long nothing but a command was waited on, since it was last asked.
    on_commands: Duration,
}

impl<'r> OpenCalls<'r> {
    /// No calls yet, timing the waits by `clock`.
    pub(super) fn timed_by(clock: &'r dyn Clock) -> Self {
        Self {
            clock: Some(clock),
            ..Self::default()
        }
    }

    /// How long nothing but a command was waited on since this was last asked,
    /// the time a person took to approve it included.
    pub(super) fn take_command_time(&mut self) -> Duration {
        std::mem::take(&mut self.on_commands)
    }

    /// Opens `call`, which runs as soon as `lane` lets it.
    pub(super) fn open(&mut self, lane: Lane, call: RunningCall<'r>) {
        match lane {
            Lane::Free => self.running.push(call),
            Lane::Read | Lane::Change | Lane::Command => {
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
    /// it and would leave nobody knowing whether it was made. A command is told
    /// to stop by `began` first, and what is seen through is its stopping.
    pub(super) async fn abandon(mut self, began: impl FnOnce() -> bool) -> Abandoned {
        let calls = self.running.len() + self.waiting.len() + self.finished.len() + usize::from(self.change.is_some());
        let waiting = |wanted| self.waiting.iter().filter(|(lane, _)| *lane == wanted).count();
        let (mut changes, mut commands) = (waiting(Lane::Change), waiting(Lane::Command));
        self.running.clear();
        self.waiting.clear();
        if let Some((lane, change)) = self.change.take() {
            if began() {
                change.await;
            } else if lane == Lane::Command {
                commands += 1;
            } else {
                changes += 1;
            }
        }
        Abandoned {
            calls,
            changes,
            commands,
        }
    }

    async fn run(&mut self) -> Option<Finished> {
        self.start_waiting();
        // Which calls run cannot change before one of them is done.
        let only_a_command = self.running.is_empty() && matches!(self.change, Some((Lane::Command, _)));
        let since = self
            .clock
            .filter(|_| only_a_command)
            .map(|clock| (clock, clock.elapsed()));
        let done = self.first().await;
        if let Some((clock, since)) = since {
            self.on_commands += clock.elapsed().saturating_sub(since);
        }
        done
    }

    /// The first running call to finish.
    async fn first(&mut self) -> Option<Finished> {
        let done = poll_fn(|task| {
            if let Some((_, change)) = &mut self.change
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
                Some((lane, _)) if lane.is_change() => self.reads == 0,
                Some(_) => true,
                None => false,
            };
            let Some((lane, call)) = starts.then(|| self.waiting.pop_front()).flatten() else {
                return;
            };
            if lane.is_change() {
                self.change = Some((lane, call));
            } else {
                self.reads += 1;
                self.running.push(call);
            }
        }
    }
}

#[cfg(test)]
mod tests;
