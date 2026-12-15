use crate::{Fault, Machine};
use zeroize::Zeroizing;

pub(crate) const POLL: u32 = 0xd538_fa00;
const SEED: u32 = 0xd538_fa20;
const ACK: u32 = 0xd518_fa40;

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

#[cfg(any(target_arch = "wasm32", test))]
impl Machine {
    pub(crate) fn park_for_clone(&mut self) -> Result<bool, Fault> {
        if self.board_clock == crate::board_clock::BoardClockSource::LegacyOneMhz {
            return Ok(false);
        }
        if !matches!(self.clone_gate, CloneGate::Ready) || self.gpu_busy() {
            return Err(Fault::Snapshot);
        }
        self.clone_gate = CloneGate::Seeking;
        let result = self.drive_gate(false);
        // The original kernel sees a zero return and keeps its current calendar and PRNG.
        self.clone_gate = CloneGate::Ready;
        result.map(|()| true)
    }

    pub(crate) fn resume_clone(&mut self, epoch_us: u64, seed: Zeroizing<[u8; 32]>) -> Result<(), Fault> {
        if self.board_clock != crate::board_clock::BoardClockSource::DarwinGenericOneGhz
            || self.cpu.mode.is_user()
            || self.cpu.idle
            || self.cpu.regs[0] != 0
            || !(1..=i64::MAX as u64).contains(&epoch_us)
            || seed.iter().all(|byte| *byte == 0)
            || self.read_virtual(
                self.cpu.pc.checked_sub(4).ok_or(Fault::Snapshot)?,
                4,
                crate::Access::Execute,
            )? != u64::from(POLL)
        {
            return Err(Fault::Snapshot);
        }
        self.cpu.regs[0] = epoch_us;
        self.clone_gate = CloneGate::Resuming { seed, offset: 0 };
        self.drive_gate(true)
    }

    fn drive_gate(&mut self, restoring: bool) -> Result<(), Fault> {
        // Bound both a missing poll and a guest that never acknowledges. Host fuel still applies.
        for _ in 0..20_000_000 {
            if (restoring && self.cpu.mode.is_user()) || self.output.len() >= 65536 {
                return Err(Fault::Snapshot);
            }
            if self.cpu.idle && !self.wake_from_interrupt() {
                return Err(Fault::Snapshot);
            }
            self.instruction()?;
            if matches!(self.clone_gate, CloneGate::Parked | CloneGate::Ready) {
                return Ok(());
            }
        }
        Err(Fault::Snapshot)
    }
}
