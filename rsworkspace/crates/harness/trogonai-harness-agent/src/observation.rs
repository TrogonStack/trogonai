//! Typed, observe-only facts about execution that session events cannot carry.
//!
//! A sink receives these as they happen and can never answer back: nothing in
//! the runtime reads a return value from it, so a slow or broken sink cannot
//! change what a turn does.

use std::cell::Cell;
use std::rc::Rc;

use trogonai_harness_types::{FinishReason, PersistedToolStatus, ProviderUsage, ToolCallId, ToolName, WorkId};

/// Execution-local ordinal of one model call; never a durable identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModelCallId(u32);

impl ModelCallId {
    /// The wire ordinal.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Why a model was asked; defined beside the network trace so a recorded
/// call carries it too.
pub use trogonai_harness_gateway::ModelPurpose;

/// How one model call ended.
#[derive(Debug, Clone, PartialEq)]
pub enum ModelEnd {
    /// The provider settled the call.
    Completed {
        /// Why the provider stopped, when it said.
        finish_reason: Option<FinishReason>,
        /// What the provider reported spending.
        usage: ProviderUsage,
        /// The tool calls this call issued, in order.
        tool_call_ids: Vec<ToolCallId>,
    },
    /// The provider refused or never answered.
    Failed {
        /// A short, content-free class of the failure.
        reason: &'static str,
    },
    /// The caller stopped the call.
    Cancelled,
}

/// One observed fact.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A model call is about to be made.
    ModelStart {
        /// The call.
        id: ModelCallId,
        /// Why it is made.
        purpose: ModelPurpose,
        /// The model asked for.
        model: String,
    },
    /// A model call ended. Exactly one per [`Event::ModelStart`].
    ModelEnd {
        /// The call.
        id: ModelCallId,
        /// What came of it.
        end: ModelEnd,
    },
    /// A tool's output was accepted into the conversation. This is distinct
    /// from the tool having finished executing, and is not a durable receipt.
    ToolResult {
        /// The call answered.
        call_id: ToolCallId,
        /// The tool that ran.
        tool_name: ToolName,
        /// How it fared.
        status: PersistedToolStatus,
        /// What the model will read.
        output: String,
    },
}

/// Receives events synchronously, in order. Must not block.
pub trait Observer {
    /// Takes one event; `work` names the durable work of a child runtime.
    fn emit(&self, work: Option<&WorkId>, event: Event);
}

/// A sink together with the ordinals one runtime numbers its calls with.
#[derive(Clone)]
pub struct Observation {
    sink: Rc<dyn Observer>,
    next_model: Rc<Cell<u32>>,
    work: Option<WorkId>,
}

impl std::fmt::Debug for Observation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Observation")
            .field("work", &self.work)
            .finish_non_exhaustive()
    }
}

impl Observation {
    /// Observes one runtime through `sink`.
    #[must_use]
    pub fn new(sink: Rc<dyn Observer>) -> Self {
        Self {
            sink,
            next_model: Rc::new(Cell::new(1)),
            work: None,
        }
    }

    /// A fresh observation for a child runtime, numbered from its own start.
    #[must_use]
    pub fn child(&self, work: WorkId) -> Self {
        Self {
            sink: Rc::clone(&self.sink),
            next_model: Rc::new(Cell::new(1)),
            work: Some(work),
        }
    }

    /// Publishes `event`.
    pub fn emit(&self, event: Event) {
        self.sink.emit(self.work.as_ref(), event);
    }

    /// Announces a model call. It ends once: explicitly, or as cancelled when
    /// dropped unfinished.
    pub fn begin_model(&self, purpose: ModelPurpose, model: &str) -> ModelCall {
        let id = ModelCallId(self.next_model.get());
        self.next_model.set(id.0.saturating_add(1));
        self.emit(Event::ModelStart {
            id,
            purpose,
            model: model.to_owned(),
        });
        ModelCall {
            observation: self.clone(),
            id,
            ended: false,
        }
    }
}

/// A model call that has been announced and not yet ended.
#[must_use]
pub struct ModelCall {
    observation: Observation,
    id: ModelCallId,
    ended: bool,
}

impl ModelCall {
    /// Ends the call with `end`.
    pub fn end(mut self, end: ModelEnd) {
        self.finish(end);
    }

    fn finish(&mut self, end: ModelEnd) {
        if !self.ended {
            self.ended = true;
            self.observation.emit(Event::ModelEnd { id: self.id, end });
        }
    }
}

impl Drop for ModelCall {
    fn drop(&mut self) {
        self.finish(ModelEnd::Cancelled);
    }
}

#[cfg(test)]
mod tests;
