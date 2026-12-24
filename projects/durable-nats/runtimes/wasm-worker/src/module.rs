use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sha2::{Digest, Sha256};
use wasmtime::component::Component;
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
pub(crate) enum CompiledGuest {
    Core(Module),
    Component(Component),
}

#[derive(Clone)]
pub struct ModuleCache {
    engine: Engine,
    modules: Arc<Mutex<HashMap<ModuleHash, CompiledGuest>>>,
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
        match self.load_guest(wasm)? {
            (hash, CompiledGuest::Core(module)) => Ok((hash, module)),
            (_, CompiledGuest::Component(_)) => {
                Err(WasmError::Compile("expected a core module".into()))
            }
        }
    }

    pub(crate) fn load_guest(&self, wasm: &[u8]) -> Result<(ModuleHash, CompiledGuest), WasmError> {
        let hash = ModuleHash::of(wasm);
        let mut modules = self.modules();
        if let Some(module) = modules.get(&hash) {
            return Ok((hash, module.clone()));
        }
        let binary = wat::parse_bytes(wasm).map_err(|e| WasmError::Compile(e.to_string()))?;
        let module = if wasmparser::Parser::is_component(&binary) {
            Component::from_binary(&self.engine, &binary).map(CompiledGuest::Component)
        } else {
            Module::from_binary(&self.engine, &binary).map(CompiledGuest::Core)
        }
        .map_err(|e| WasmError::Compile(e.to_string()))?;
        self.compilations.fetch_add(1, Ordering::SeqCst);
        modules.insert(hash.clone(), module.clone());
        Ok((hash, module))
    }

    pub fn compilations(&self) -> usize {
        self.compilations.load(Ordering::SeqCst)
    }

    pub fn len(&self) -> usize {
        self.modules().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    // A panic while compiling cannot leave the map half-written, because a module is
    // inserted only after it compiles, so a poisoned lock still guards a valid cache.
    fn modules(&self) -> MutexGuard<'_, HashMap<ModuleHash, CompiledGuest>> {
        self.modules.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY_MODULE: &[u8] = b"\0asm\x01\0\0\0";

    #[test]
    fn a_poisoned_cache_keeps_serving_modules() {
        let cache = ModuleCache::new().unwrap();
        let shared = cache.clone();
        let _ = std::thread::spawn(move || {
            let _guard = shared.modules.lock().unwrap();
            panic!("poison the module cache lock");
        })
        .join();
        assert!(cache.modules.is_poisoned());

        let (hash, _) = cache.load(EMPTY_MODULE).unwrap();
        assert_eq!(cache.load(EMPTY_MODULE).unwrap().0, hash);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.compilations(), 1);
    }
}
