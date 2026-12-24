#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineDisposition {
    Runnable,
    Idle,
    Halted { reason: u64 },
}

pub struct MachineStep {
    pub console: Vec<u8>,
    pub disposition: MachineDisposition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionLocation {
    pub program_counter: u64,
    pub instructions: u64,
    pub instruction: Option<u32>,
}

impl std::fmt::Display for ExecutionLocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "PC {:#018x} after {} instructions",
            self.program_counter, self.instructions
        )?;
        if let Some(op) = self.instruction {
            write!(f, " (opcode {op:#010x})")?;
        }
        Ok(())
    }
}
