use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};
use wasmtime::{Config, Engine, Module};

use crate::WasmError;

pub const MODULE_TAG: &str = "workflow:module";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModuleHash(String);

impl ModuleHash {
    pub fn of(wasm: &[u8]) -> Self {
        let digest = Sha256::digest(wasm);
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        Self(format!("sha256:{hex}"))
    }

    pub fn parse(tag: &str) -> Self {
        Self(tag.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ModuleHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone)]
pub struct ModuleCache {
    engine: Engine,
    modules: Arc<Mutex<HashMap<ModuleHash, Module>>>,
    compilations: Arc<AtomicUsize>,
}

impl ModuleCache {
    pub fn new() -> Result<Self, WasmError> {
        let mut config = Config::new();
        config.cranelift_nan_canonicalization(true);
        config.wasm_relaxed_simd(false);
        config.consume_fuel(true);
        let engine = Engine::new(&config).map_err(|e| WasmError::Compile(e.to_string()))?;
        Ok(Self {
            engine,
            modules: Arc::default(),
            compilations: Arc::default(),
        })
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    pub fn load(&self, wasm: &[u8]) -> Result<(ModuleHash, Module), WasmError> {
        let hash = ModuleHash::of(wasm);
        let mut modules = self.modules.lock().expect("module cache poisoned");
        if let Some(module) = modules.get(&hash) {
            return Ok((hash, module.clone()));
        }
        let module =
            Module::new(&self.engine, wasm).map_err(|e| WasmError::Compile(e.to_string()))?;
        self.compilations.fetch_add(1, Ordering::SeqCst);
        modules.insert(hash.clone(), module.clone());
        Ok((hash, module))
    }

    pub fn compilations(&self) -> usize {
        self.compilations.load(Ordering::SeqCst)
    }

    pub fn len(&self) -> usize {
        self.modules.lock().expect("module cache poisoned").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
