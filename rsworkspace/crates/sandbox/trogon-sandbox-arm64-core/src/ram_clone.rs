pub(crate) mod constants;

use crate::{Fault, Machine};
use zeroize::Zeroizing;

use constants::{ACK, POLL, SEED};

#[derive(Default)]
pub(crate) enum CloneGate {
    #[default]
    Disabled,
    Ready,
    Seeking,
    Parked,
    Resuming {
        seed: Zeroizing<[u8; 32]>,
        offset: usize,
    },
}

impl Machine {
    pub(crate) fn clone_register(&mut self, op: u32, dst: usize) -> Result<bool, Fault> {
        if self.cpu.mode.is_user() || matches!(self.clone_gate, CloneGate::Disabled) {
            return Ok(false);
        }
        match (&mut self.clone_gate, op & !31) {
            (CloneGate::Ready | CloneGate::Seeking, POLL) if dst == 0 => {
                self.cpu.regs[0] = 0;
                if matches!(self.clone_gate, CloneGate::Seeking) {
                    self.clone_gate = CloneGate::Parked;
                }
            }
            (CloneGate::Resuming { seed, offset }, SEED) if *offset < seed.len() && dst < 31 => {
                let word = seed[*offset..*offset + 8].try_into().map_err(|_| Fault::Snapshot)?;
                self.cpu.regs[dst] = u64::from_le_bytes(word);
                *offset += 8;
            }
            (CloneGate::Resuming { offset: 32, .. }, ACK) if self.cpu.read(dst, false) == 1 => {
                self.clone_gate = CloneGate::Ready;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}
