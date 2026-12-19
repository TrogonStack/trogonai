use crate::{
    Fault, Machine,
    ram_clone::{CloneGate, constants::POLL},
};
use zeroize::Zeroizing;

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
