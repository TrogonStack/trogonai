use sha2::{Digest as _, Sha256};
use wasmtime::{Config, Engine, Module};

use crate::{MachineError, MachineLimits};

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
}
