use super::*;

impl Machine {
    pub(super) fn execute(&mut self) -> Result<(), Fault> {
        let pc = self.cpu.pc;
        if pc & 3 != 0 {
            return Err(Fault::Address(pc));
        }
        let stepping = self.cpu.debug.monitor & 1 != 0
            && (self.cpu.mode.is_user() || (self.cpu.daif & 8 == 0 && self.cpu.debug.monitor & (1 << 13) != 0));
        if stepping && !self.cpu.single_step {
            return Err(Fault::SoftwareStep);
        }
        if self.cpu.debug.active(self.cpu.daif, self.cpu.mode)
            && self.cpu.debug.at_instruction(pc, self.cpu.contextidr, self.cpu.mode)
        {
            return Err(Fault::Debug {
                address: pc,
                access: crate::Access::Execute,
            });
        }
        let op = self.read_virtual(pc, 4, crate::Access::Execute)? as u32;
        self.cpu.check_system_access(op)?;
        let mut next = pc.wrapping_add(4);
        let decoded = Decoded::new(op);
        if !matches!(decoded.operands, Operands::Fallback) {
            self.execute_decoded(decoded, pc, op)?;
        } else {
            next = self.execute_fallback(decoded, pc, op, next)?;
        }
        self.cpu.pc = next;
        if stepping && op != 0xd69f_03e0 {
            self.cpu.single_step = false;
        }
        let previous_counter = self.cpu.counter();
        self.cpu.retired = self.cpu.retired.wrapping_add(1);
        self.cpu.record_counter_events(previous_counter);
        if self.cpu.idle {
            self.wake_from_interrupt();
        }
        Ok(())
    }
}
