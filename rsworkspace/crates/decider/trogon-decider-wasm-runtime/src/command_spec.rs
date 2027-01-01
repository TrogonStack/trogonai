use trogon_decider_runtime::WritePrecondition;
use trogon_decider_wit::host;

use crate::CommandType;

/// Load-time-validated command declaration from a module descriptor.
///
/// The module loader validates the command type and converts its write precondition
/// to the native type before any commands execute.
#[derive(Debug, Clone)]
pub struct WasmCommandSpec {
    command_type: CommandType,
    write_precondition: WritePrecondition,
}

impl WasmCommandSpec {
    pub(crate) fn new(command_type: CommandType, write_precondition: WritePrecondition) -> Self {
        Self {
            command_type,
            write_precondition,
        }
    }

    /// Returns the command type this specification declares.
    pub fn command_type(&self) -> &CommandType {
        &self.command_type
    }

    /// Returns the concurrency guard the module declares for this command.
    pub fn write_precondition(&self) -> WritePrecondition {
        self.write_precondition
    }
}

/// Projects the WIT write precondition onto the domain enum the execution path resolves against.
///
/// Both types are foreign to this crate, so a `From` impl would violate the orphan rules; a plain
/// function keeps the mapping local instead.
pub(crate) fn to_write_precondition(value: host::WritePrecondition) -> WritePrecondition {
    match value {
        host::WritePrecondition::StreamUnchanged => WritePrecondition::StreamUnchanged,
        host::WritePrecondition::NoStream => WritePrecondition::NoStream,
        host::WritePrecondition::StreamExists => WritePrecondition::StreamExists,
        host::WritePrecondition::Any => WritePrecondition::Any,
    }
}
