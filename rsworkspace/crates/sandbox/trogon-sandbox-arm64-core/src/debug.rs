use crate::{Access, Fault, Machine};

impl Machine {
    pub(crate) fn observe_data(&self, address: u64, bytes: usize, access: Access) -> Result<(), Fault> {
        let debug = &self.cpu.debug;
        if debug.active(self.cpu.daif, self.cpu.mode)
            && debug.at_data(address, bytes, access, self.cpu.contextidr, self.cpu.mode)
        {
            return Err(Fault::Debug { address, access });
        }
        Ok(())
    }

    pub(crate) fn debug_comparator(&mut self, op: u32) -> Result<(), Fault> {
        let index = ((op >> 8) & 15) as usize;
        let kind = (op >> 5) & 3;
        let rt = (op & 31) as usize;
        let value = self.cpu.read(rt, false);
        let bank = if kind & 2 == 0 {
            &mut self.cpu.debug.breakpoints
        } else {
            &mut self.cpu.debug.watchpoints
        };
        let comparator = bank.get_mut(index).ok_or(Fault::Instruction { pc: self.cpu.pc, op })?;
        if op & (1 << 21) != 0 {
            let result = if kind & 1 == 0 {
                comparator.value
            } else {
                u64::from(comparator.control)
            };
            self.cpu.write(rt, false, result);
        } else if kind & 1 == 0 {
            comparator.value = value;
        } else {
            comparator.control = value as u32;
        }
        Ok(())
    }
}
