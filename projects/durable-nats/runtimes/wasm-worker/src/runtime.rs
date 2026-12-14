//! Runtime declared at root creation. A replacement worker may run a different
//! build, so this is evidence for replay, not an attestation of every attempt.
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::module::CompiledGuest;
use crate::{BatchCap, ByteLimit, CaptureError, Fuel, HttpPolicy, Limits, MemoryCap};

pub const RUNTIME_TAG: &str = "workflow:wasm-runtime";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostInterface {
    #[serde(rename = "durable@1")]
    Core,
    #[serde(rename = "durable:nats/workflow@1.0.0")]
    Component,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Runtime {
    pub wasmtime: String,
    pub host: HostInterface,
    pub fuel: u64,
    pub memory_bytes: usize,
    pub batch_entries: usize,
    pub request_bytes: usize,
}

impl Runtime {
    pub(crate) fn current(module: &CompiledGuest, limits: Limits, request: ByteLimit) -> Self {
        Self {
            // Wasmtime depends on exactly its own release of wasmtime-environ.
            wasmtime: wasmtime_environ::VERSION.into(),
            host: match module {
                CompiledGuest::Core(_) => HostInterface::Core,
                CompiledGuest::Component(_) => HostInterface::Component,
            },
            fuel: limits.fuel.get(),
            memory_bytes: limits.memory.get(),
            batch_entries: limits.batch.get(),
            request_bytes: request.get(),
        }
    }

    pub(crate) fn parse(tag: &str) -> Result<Self, CaptureError> {
        let runtime: Self = serde_json::from_str(tag).map_err(|_| CaptureError::Corrupt)?;
        // Reports may print the version. Admit only a numeric release triple.
        let mut version = runtime.wasmtime.split('.');
        for _ in 0..3 {
            let part = version.next().ok_or(CaptureError::Corrupt)?;
            if part.parse::<u32>().is_err()
                || part.starts_with('+')
                || (part.starts_with('0') && part.len() > 1)
            {
                return Err(CaptureError::Corrupt);
            }
        }
        if version.next().is_some() || runtime.batch_entries == 0 {
            return Err(CaptureError::Corrupt);
        }
        Ok(runtime)
    }

    // A capture is unsigned. It can constrain execution but cannot authorize
    // more work than the debugger would permit for a legacy capture.
    pub(crate) fn replay_limits(&self) -> Option<(Limits, ByteLimit)> {
        let max = Limits::default();
        if self.fuel > max.fuel.get()
            || self.memory_bytes > max.memory.get()
            || self.batch_entries > max.batch.get()
            || self.request_bytes > HttpPolicy::default().request_limit().get()
        {
            return None;
        }
        Some((
            Limits {
                fuel: Fuel::new(self.fuel),
                memory: MemoryCap::bytes(self.memory_bytes),
                batch: BatchCap::new(self.batch_entries)?,
            },
            ByteLimit::new(self.request_bytes),
        ))
    }
}

impl fmt::Display for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Wasmtime {}, {} host, {} fuel, {} memory bytes, {} batch entries, {} request bytes",
            self.wasmtime,
            serde_json::to_value(self.host).map_err(|_| fmt::Error)?,
            self.fuel,
            self.memory_bytes,
            self.batch_entries,
            self.request_bytes
        )
    }
}
