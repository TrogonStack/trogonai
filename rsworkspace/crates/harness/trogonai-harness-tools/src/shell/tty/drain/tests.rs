use futures_executor::block_on;
use trogonai_harness_tooling::command_contract::CommandStatus;

use super::*;

/// A journal that keeps at most `limit` bytes and drops the oldest past it,
/// read or not, the way a live terminal session's journal drops
/// checkpoint-covered segments.
struct Journal {
    limit: usize,
    bytes_per_ms: usize,
    exits_after_ms: Option<u32>,
    elapsed_ms: u32,
    written: Vec<u8>,
    available_from: usize,
    cursor: usize,
    collected: Vec<u8>,
    gap: bool,
    waits: Vec<u32>,
}

impl Journal {
    fn new(limit: usize, bytes_per_ms: usize) -> Self {
        Self {
            limit,
            bytes_per_ms,
            exits_after_ms: None,
            elapsed_ms: 0,
            written: Vec::new(),
            available_from: 0,
            cursor: 0,
            collected: Vec::new(),
            gap: false,
            waits: Vec::new(),
        }
    }

    fn read(&mut self) {
        if self.cursor < self.available_from {
            self.gap = true;
            self.cursor = self.available_from;
        }
        self.collected.extend_from_slice(&self.written[self.cursor..]);
        self.cursor = self.written.len();
    }
}

impl SlicedWait for Journal {
    async fn wait(&mut self, ceiling_ms: u32) -> Result<SnapshotState, ShellCallError> {
        self.waits.push(ceiling_ms);
        let ran_ms = self
            .exits_after_ms
            .map_or(ceiling_ms, |exit| exit.saturating_sub(self.elapsed_ms).min(ceiling_ms));
        self.elapsed_ms += ran_ms;
        let count = self.bytes_per_ms * ran_ms as usize;
        self.written
            .extend((self.written.len()..self.written.len() + count).map(|index| (index % 251) as u8));
        self.available_from = self.available_from.max(self.written.len().saturating_sub(self.limit));
        Ok(if self.exits_after_ms.is_some_and(|exit| self.elapsed_ms >= exit) {
            SnapshotState::Completed(CommandStatus::ExitCode(0))
        } else {
            SnapshotState::Running
        })
    }

    async fn drain(&mut self, _state: SnapshotState) -> Result<(), ShellCallError> {
        self.read();
        Ok(())
    }
}

#[test]
fn a_wait_that_writes_past_the_journal_limit_keeps_the_head() {
    let mut journal = Journal::new(64 * 1024, 8);
    let state = block_on(wait_sliced(&mut journal, 120_000)).expect("the wait runs");
    journal.read();

    assert_eq!(SnapshotState::Running, state);
    assert!(
        journal.written.len() > journal.limit,
        "the run wrote past the journal limit"
    );
    assert!(!journal.gap, "nothing was dropped before it was read");
    assert_eq!(journal.written, journal.collected);
    assert_eq!(
        120_000,
        journal.waits.iter().sum::<u32>(),
        "the wait still lasts its whole window"
    );
}

#[test]
fn a_wait_stops_slicing_once_the_session_exits() {
    let mut journal = Journal::new(64 * 1024, 1);
    journal.exits_after_ms = Some(2_500);
    let state = block_on(wait_sliced(&mut journal, 120_000)).expect("the wait runs");

    assert_eq!(SnapshotState::Completed(CommandStatus::ExitCode(0)), state);
    assert_eq!(vec![1_000, 1_000, 1_000], journal.waits);
}

#[test]
fn a_short_wait_is_one_slice() {
    let mut journal = Journal::new(64 * 1024, 1);
    block_on(wait_sliced(&mut journal, 300)).expect("the wait runs");

    assert_eq!(vec![300], journal.waits);
}

#[test]
fn a_burst_past_the_limit_within_one_slice_is_reported_as_a_gap() {
    let mut journal = Journal::new(64 * 1024, 128);
    block_on(wait_sliced(&mut journal, 2_000)).expect("the wait runs");
    journal.read();

    assert!(
        journal.gap,
        "a burst larger than the journal within one slice is still dropped"
    );
}
