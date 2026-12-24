use crate::{ColdBoot, Machine, MachineError, Runtime, SparseDisk, checkpoint};

impl Runtime {
    pub fn cold_boot(&self, disk: SparseDisk, boot: ColdBoot<'_>) -> Result<Machine, MachineError> {
        let mut machine = Machine::instantiate(self, disk)?;
        machine.boot(boot)?;
        Ok(machine)
    }

    pub fn restore_boot_snapshot(&self, disk: SparseDisk, state: &[u8]) -> Result<Machine, MachineError> {
        let mut machine = Machine::instantiate(self, disk)?;
        machine.restore(state)?;
        Ok(machine)
    }

    pub fn restore_checkpoint(&self, disk: SparseDisk, blob: &[u8]) -> Result<Machine, MachineError> {
        let state = checkpoint::decode(blob, &self.digest, disk.digest())?;
        self.restore_boot_snapshot(disk, state)
    }
}
