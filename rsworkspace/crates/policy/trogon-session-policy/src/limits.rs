use serde::{Deserialize, Serialize};

use crate::{
    CommandSeconds, LimitsInput, MemoryMib, ModelCallBudget, PayloadBytes, PolicyError, ProcessLimit, ToolCallBudget,
};

/// Bounded resource ceilings chosen by the trusted host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "LimitsInput", into = "LimitsInput")]
pub struct Limits {
    command_seconds: CommandSeconds,
    memory_mib: MemoryMib,
    processes: ProcessLimit,
    payload_bytes: PayloadBytes,
    model_calls: ModelCallBudget,
    tool_calls: ToolCallBudget,
}

impl Limits {
    pub fn new(
        command_seconds: CommandSeconds,
        memory_mib: MemoryMib,
        processes: ProcessLimit,
        payload_bytes: PayloadBytes,
        model_calls: ModelCallBudget,
        tool_calls: ToolCallBudget,
    ) -> Self {
        Self {
            command_seconds,
            memory_mib,
            processes,
            payload_bytes,
            model_calls,
            tool_calls,
        }
    }

    pub fn command_seconds(self) -> u32 {
        self.command_seconds.get()
    }
    pub fn memory_mib(self) -> u32 {
        self.memory_mib.get()
    }
    pub fn processes(self) -> u32 {
        self.processes.get()
    }
    pub fn payload_bytes(self) -> u32 {
        self.payload_bytes.get()
    }
    pub fn model_calls(self) -> u32 {
        self.model_calls.get()
    }
    pub fn tool_calls(self) -> u32 {
        self.tool_calls.get()
    }
}

impl TryFrom<LimitsInput> for Limits {
    type Error = PolicyError;
    fn try_from(value: LimitsInput) -> Result<Self, Self::Error> {
        Ok(Self::new(
            CommandSeconds::new(value.command_seconds)?,
            MemoryMib::new(value.memory_mib)?,
            ProcessLimit::new(value.processes)?,
            PayloadBytes::new(value.payload_bytes)?,
            ModelCallBudget::new(value.model_calls)?,
            ToolCallBudget::new(value.tool_calls)?,
        ))
    }
}

impl From<Limits> for LimitsInput {
    fn from(value: Limits) -> Self {
        Self {
            command_seconds: value.command_seconds(),
            memory_mib: value.memory_mib(),
            processes: value.processes(),
            payload_bytes: value.payload_bytes(),
            model_calls: value.model_calls(),
            tool_calls: value.tool_calls(),
        }
    }
}
