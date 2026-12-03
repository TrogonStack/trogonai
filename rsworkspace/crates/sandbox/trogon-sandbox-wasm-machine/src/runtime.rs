use sha2::{Digest as _, Sha256};
use wasmtime::{Config, Engine, Module};

use crate::{ColdBoot, Machine, MachineError, MachineLimits, SparseDisk, checkpoint};

pub struct Runtime {
    pub(crate) engine: Engine,
    pub(crate) module: Module,
    pub(crate) digest: [u8; 32],
    pub(crate) limits: MachineLimits,
    pub(crate) metal: bool,
}

impl Runtime {
    pub fn compile(module: &[u8], limits: MachineLimits) -> Result<Self, MachineError> {
        let mut config = Config::new();
        config.consume_fuel(true);
        let engine = Engine::new(&config)?;
        let compiled = Module::from_binary(&engine, module)?;
        Ok(Self {
            engine,
            module: compiled,
            digest: Sha256::digest(module).into(),
            limits,
            metal: false,
        })
    }

    /// Require a native compute adapter for each machine created by this runtime.
    pub fn with_metal(mut self) -> Self {
        self.metal = true;
        self
    }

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
