//! Which of the bytes already written a surface may still take back.
//!
//! Nothing here knows what is being drawn or whether anything is still running.
//! It is handed the boundaries a prepared flow found and it picks the earliest
//! one, which is the only arithmetic that has to be right: released too early,
//! an edit lands after text the surface can no longer reach.

/// Whether output can be taken back at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Policy {
    /// Only the part nothing can still change may be released.
    #[default]
    FinalityGated,
    /// Nothing is ever rewritten, so everything may be released.
    AppendOnly,
}

/// The first byte of a tool turn that may still be rewritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolTurnFloor {
    /// The turn that owns those bytes.
    pub turn: trogonai_harness_types::TurnId,
    /// Where its output starts.
    pub start_byte: usize,
}

/// Every boundary a prepared flow found, before anything is known about what is
/// still running.
///
/// Here the list owns itself, so both are derived.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Candidates {
    /// Where the pinned view of a file mutation starts, when one is pinned.
    pub mutation_pin_start: Option<usize>,
    /// Where the assistant's last, still-growing paragraph starts.
    pub assistant_tail_start: Option<usize>,
    /// Where each tool turn's output starts.
    pub tool_turn_floors: Vec<ToolTurnFloor>,
}

/// What the surface has decided about its own output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    /// Whether anything may be taken back.
    pub policy: Policy,
    /// Whether the assistant's last paragraph can still be rewritten.
    pub assistant_tail_writable: bool,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    /// A finality-gated surface whose assistant tail is still being written.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            policy: Policy::FinalityGated,
            assistant_tail_writable: true,
        }
    }

    /// The same surface, now sure or unsure about its assistant tail.
    #[must_use]
    pub const fn with_assistant_tail_writable(mut self, writable: bool) -> Self {
        self.assistant_tail_writable = writable;
        self
    }

    /// The earliest byte that is not final yet.
    ///
    /// `None` means the whole prepared flow may be released. A tool turn at or
    /// below `finalized_tool_turn_watermark` has finished and no longer holds
    /// its bytes back.
    #[must_use]
    pub fn finality_floor(
        self,
        candidates: &Candidates,
        finalized_tool_turn_watermark: trogonai_harness_types::TurnId,
        replaceable_start: Option<usize>,
    ) -> Option<usize> {
        if self.policy == Policy::AppendOnly {
            return None;
        }

        let mut floor = candidates.mutation_pin_start;
        for turn_floor in &candidates.tool_turn_floors {
            if turn_floor.turn <= finalized_tool_turn_watermark {
                continue;
            }
            floor = earlier(floor, turn_floor.start_byte);
        }
        if let Some(start) = replaceable_start {
            floor = earlier(floor, start);
        }
        if self.assistant_tail_writable
            && let Some(start) = candidates.assistant_tail_start
        {
            floor = earlier(floor, start);
        }
        floor
    }
}

fn earlier(current: Option<usize>, candidate: usize) -> Option<usize> {
    Some(match current {
        Some(value) => value.min(candidate),
        None => candidate,
    })
}

#[cfg(test)]
mod tests;
