#[cfg(test)]
mod boot_entropy_tests;
mod metal;
mod runtime;

use std::num::NonZeroU32;
use std::time::{SystemTime, UNIX_EPOCH};

use wasmtime::{
    Caller, Extern, Instance, Linker, Memory, Store, StoreLimits, StoreLimitsBuilder, WasmParams, WasmResults,
};
use zeroize::Zeroizing;

#[cfg(feature = "exception-retirement-observation")]
use crate::ExceptionRetirementObservation as Observation;
use crate::{
    BootEntropy, ColdBoot, Initrd, MachineDisposition, MachineError, MachineStep, Runtime, SparseDisk, checkpoint,
};

struct State {
    disk: SparseDisk,
    limits: StoreLimits,
}

pub struct Machine {
    instance: Instance,
    memory: Memory,
    store: Store<State>,
    stats: u32,
    fuel: u64,
    memory_budget: usize,
    runtime_digest: [u8; 32],
    poisoned: bool,
    metal: Option<metal::Metal>,
}

impl Machine {
    pub(crate) fn instantiate(runtime: &Runtime, disk: SparseDisk) -> Result<Self, MachineError> {
        let mut linker = Linker::new(&runtime.engine);
        linker.func_wrap(
            "env",
            "host_fetch_disk_chunk",
            |mut caller: Caller<'_, State>, index: u32, address: u32, capacity: u32| -> i32 {
                let Some(chunk) = caller.data().disk.chunks.get(&index).cloned() else {
                    return -1;
                };
                let Some(memory) = caller.get_export("memory").and_then(Extern::into_memory) else {
                    return -1;
                };
                if chunk.len() > capacity as usize || memory.write(&mut caller, address as usize, &chunk).is_err() {
                    return -1;
                }
                i32::try_from(chunk.len()).unwrap_or(-1)
            },
        )?;
        let memory_budget = runtime.limits.memory_bytes.get();
        let limits = StoreLimitsBuilder::new()
            .memory_size(memory_budget)
            .table_elements(65_536)
            .memories(1)
            .tables(1)
            .instances(1)
            .build();
        let state = State { disk, limits };
        let mut store = Store::new(&runtime.engine, state);
        store.limiter(|state| &mut state.limits);
        let fuel = runtime.limits.fuel_per_operation.get();
        store.set_fuel(fuel)?;
        let instance = linker.instantiate(&mut store, &runtime.module)?;
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or(MachineError::MissingMemory)?;
        let mut machine = Self {
            store,
            instance,
            memory,
            stats: 0,
            fuel,
            memory_budget,
            runtime_digest: runtime.digest,
            poisoned: false,
            metal: None,
        };
        machine.stats = machine.alloc(64)?;
        let disk = machine.store.data().disk.clone();
        machine.with_input(&disk.bitmap, |machine, p, n| {
            let code = machine.call(
                "vm_configure_disk",
                (disk.size, disk.chunk_bytes, disk.compression.code(), p, n),
            )?;
            machine.check(code)
        })?;
        if runtime.metal {
            machine.metal = Some(metal::Metal::open(&mut machine)?);
        }
        Ok(machine)
    }

    pub(crate) fn call<P: WasmParams, R: WasmResults>(&mut self, name: &str, params: P) -> Result<R, MachineError> {
        if self.poisoned {
            return Err(MachineError::Poisoned);
        }
        let function = self.instance.get_typed_func::<P, R>(&mut self.store, name)?;
        let result = function.call(&mut self.store, params);
        self.poisoned = result.is_err();
        Ok(result?)
    }

    fn alloc(&mut self, size: u32) -> Result<u32, MachineError> {
        if size == 0 {
            return Ok(0);
        }
        let address: u32 = self.call("wasm_alloc", size)?;
        if address == 0 {
            return Err(MachineError::Allocation);
        }
        Ok(address)
    }

    pub(crate) fn with_input<T>(
        &mut self,
        input: &[u8],
        use_input: impl FnOnce(&mut Self, u32, u32) -> Result<T, MachineError>,
    ) -> Result<T, MachineError> {
        let size = u32::try_from(input.len()).map_err(|_| MachineError::InvalidBuffer)?;
        let ptr = self.alloc(size)?;
        let result = self
            .memory
            .write(&mut self.store, ptr as usize, input)
            .map_err(|_| MachineError::InvalidBuffer)
            .and_then(|()| use_input(self, ptr, size));
        if size != 0 && !self.poisoned {
            let cleanup = self.call::<_, ()>("wasm_dealloc", (ptr, size));
            if result.is_ok() {
                cleanup?;
            }
        }
        result
    }

    pub(crate) fn view(&self, ptr: u32, len: u32) -> Result<&[u8], MachineError> {
        let start = ptr as usize;
        let end = start.checked_add(len as usize).ok_or(MachineError::InvalidBuffer)?;
        self.memory
            .data(&self.store)
            .get(start..end)
            .ok_or(MachineError::InvalidBuffer)
    }

    pub(crate) fn metal_memory(&mut self) -> Result<&mut [u8], MachineError> {
        let ptr = self.call::<_, u32>("vm_metal_shm_ptr", ())? as usize;
        let len = self.call::<_, u32>("vm_metal_shm_len", ())? as usize;
        if len > metal::SHARED_BYTES {
            return Err(MachineError::InvalidBuffer);
        }
        let end = ptr.checked_add(len).ok_or(MachineError::InvalidBuffer)?;
        self.memory
            .data_mut(&mut self.store)
            .get_mut(ptr..end)
            .ok_or(MachineError::InvalidBuffer)
    }

    pub(crate) fn check(&mut self, code: i32) -> Result<(), MachineError> {
        if code == 0 {
            return Ok(());
        }
        let ptr = self.call("vm_last_error_ptr", ())?;
        let len: u32 = self.call("vm_last_error_len", ())?;
        let detail = String::from_utf8_lossy(self.view(ptr, len.min(4096))?).into_owned();
        Err(MachineError::Refused { code, detail })
    }

    pub(crate) fn boot(&mut self, boot: ColdBoot<'_>) -> Result<(), MachineError> {
        let memory_mib = boot.memory_mib.get();
        if u64::from(memory_mib) * 1_048_576 > self.memory_budget as u64 {
            return Err(MachineError::MemoryBudget);
        }
        let (initrd, gzip) = match boot.initrd {
            Initrd::Raw(b) => (b, 0_u32),
            Initrd::Gzip(b) => (b, 1_u32),
        };
        if boot.kernel.is_empty() || initrd.is_empty() {
            return Err(MachineError::EmptyBootImage);
        }
        let mut seed = Zeroizing::new(vec![0_u8; boot.entropy.seed_len()]);
        getrandom::fill(&mut seed)?;
        if matches!(boot.entropy, BootEntropy::DarwinXnuRandomSeed)
            && seed[BootEntropy::LINUX_SEED_LEN..].iter().all(|byte| *byte == 0)
        {
            return Err(MachineError::BootEntropy);
        }
        let epoch = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
        self.store.set_fuel(self.fuel)?;
        self.with_input(boot.kernel, |m, kp, kl| {
            m.with_input(initrd, |m, ip, il| {
                m.with_input(boot.arguments.as_bytes(), |m, ap, al| {
                    m.with_input(&seed, |m, sp, sl| {
                        let code = m.call(
                            "vm_cold_boot",
                            (memory_mib, epoch, kp, kl, ip, il, gzip, ap, al, sp, sl),
                        )?;
                        m.check(code)
                    })
                })
            })
        })
    }

    pub(crate) fn restore(&mut self, state: &[u8]) -> Result<(), MachineError> {
        if state.is_empty() {
            return Err(MachineError::CheckpointFormat);
        }
        self.store.set_fuel(self.fuel)?;
        self.with_input(state, |m, p, n| {
            if state.starts_with(b"TRGARM25") {
                return Err(MachineError::CheckpointFormat);
            }
            if state.starts_with(b"TRGARM26") {
                let mut seed = Zeroizing::new([0_u8; 32]);
                getrandom::fill(&mut *seed)?;
                if seed.iter().all(|byte| *byte == 0) {
                    return Err(MachineError::BootEntropy);
                }
                let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros();
                let epoch = u64::try_from(now).map_err(|_| MachineError::ManagedBootClock)?;
                return m.with_input(&*seed, |m, sp, sn| {
                    let code = m.call("vm_restore_clone", (p, n, epoch, sp, sn))?;
                    m.check(code)
                });
            }
            let code = m.call("vm_restore_snapshot", (p, n))?;
            m.check(code)
        })
    }

    pub fn write_console(&mut self, input: &[u8]) -> Result<(), MachineError> {
        self.store.set_fuel(self.fuel)?;
        for part in input.chunks(65536) {
            self.with_input(part, |m, p, n| m.call::<_, ()>("vm_push_console_input", (p, n)))?;
        }
        Ok(())
    }

    pub fn step(&mut self, instructions: NonZeroU32) -> Result<MachineStep, MachineError> {
        self.store.set_fuel(self.fuel)?;
        self.call::<_, u32>("vm_step_batch", instructions.get())?;
        if let Some(mut metal) = self.metal.take() {
            let result = metal.tick(self);
            self.metal = Some(metal);
            result?;
        }
        let len = self.call("vm_drain_console", ())?;
        let ptr = self.call("vm_console_ptr", ())?;
        let console = self.view(ptr, len)?.to_vec();
        self.call::<_, ()>("vm_stats", self.stats)?;
        let reason = self.stat_word(16)?;
        let disposition = if self.stat_word(24)? != 0 {
            MachineDisposition::Halted { reason }
        } else if reason == 1 {
            MachineDisposition::Idle
        } else {
            MachineDisposition::Runnable
        };
        Ok(MachineStep { console, disposition })
    }

    fn stat_word(&self, offset: usize) -> Result<u64, MachineError> {
        let field = self
            .view(self.stats, 64)?
            .get(offset..offset + 8)
            .ok_or(MachineError::InvalidBuffer)?;
        Ok(u64::from_le_bytes(
            field.try_into().map_err(|_| MachineError::InvalidBuffer)?,
        ))
    }

    /// CPU location reported by the most recent step. Older modules can omit the fault opcode.
    pub fn execution_location(&mut self) -> Result<crate::ExecutionLocation, MachineError> {
        let program_counter = self.stat_word(0)?;
        let instructions = self.stat_word(8)?;
        let halted = self.stat_word(24)? != 0;
        let instruction = if halted
            && self
                .instance
                .get_export(&mut self.store, "vm_fault_instruction")
                .is_some()
        {
            u32::try_from(self.call::<_, i64>("vm_fault_instruction", ())?).ok()
        } else {
            None
        };
        Ok(crate::ExecutionLocation {
            program_counter,
            instructions,
            instruction,
        })
    }

    pub(crate) fn has_export(&mut self, name: &str) -> bool {
        self.instance.get_export(&mut self.store, name).is_some()
    }

    pub(crate) fn require<P: WasmParams, R: WasmResults>(&mut self, names: &[&str]) -> Result<(), MachineError> {
        for name in names {
            self.instance.get_typed_func::<P, R>(&mut self.store, name)?;
        }
        Ok(())
    }

    /// Check the command, telemetry and fixed-network interfaces used after boot.
    pub fn verify_managed_abi(&mut self) -> Result<(), MachineError> {
        self.require::<(), u32>(&[
            "vm_console_ptr",
            "vm_drain_console",
            "vm_last_error_len",
            "vm_last_error_ptr",
            "vm_net_drain_wisp",
            "vm_net_wisp_ptr",
        ])?;
        self.require::<u32, u32>(&["vm_step_batch"])?;
        self.require::<u32, ()>(&["vm_stats", "vm_net_set_connected"])?;
        self.require::<(u32, u32), ()>(&["vm_push_console_input", "vm_net_push_wisp"])?;
        self.require::<f64, ()>(&["vm_net_poll"])?;
        self.require::<u32, i32>(&["vm_net_stream_rx_room"])
    }

    pub fn enable_network(&mut self) -> Result<(), MachineError> {
        self.store.set_fuel(self.fuel)?;
        self.call("vm_net_set_connected", 1_u32)
    }

    pub fn poll_network(&mut self, elapsed_ms: f64) -> Result<(), MachineError> {
        self.store.set_fuel(self.fuel)?;
        self.call("vm_net_poll", elapsed_ms)
    }

    pub fn receive_frame(&mut self) -> Result<Option<Vec<u8>>, MachineError> {
        self.store.set_fuel(self.fuel)?;
        let len = self.call("vm_net_drain_wisp", ())?;
        if len == 0 {
            return Ok(None);
        }
        if len > 65536 {
            return Err(MachineError::InvalidBuffer);
        }
        let ptr = self.call("vm_net_wisp_ptr", ())?;
        Ok(Some(self.view(ptr, len)?.to_vec()))
    }

    pub fn send_frame(&mut self, frame: &[u8]) -> Result<(), MachineError> {
        self.store.set_fuel(self.fuel)?;
        self.with_input(frame, |m, p, n| m.call("vm_net_push_wisp", (p, n)))
    }

    pub fn receive_room(&mut self, stream: u32) -> Result<Option<usize>, MachineError> {
        self.store.set_fuel(self.fuel)?;
        let room: i32 = self.call("vm_net_stream_rx_room", stream)?;
        Ok(usize::try_from(room).ok())
    }

    pub fn supports_disk_checkpoints(&mut self) -> bool {
        self.instance
            .get_typed_func::<(u32, u32), i32>(&mut self.store, "vm_restore_disk_snapshot")
            .is_ok()
    }

    pub fn disk_checkpoint(&mut self) -> Result<Vec<u8>, MachineError> {
        self.store.set_fuel(self.fuel)?;
        let code = self.call("vm_save_snapshot", 2_u32)?;
        self.check(code)?;
        let ptr = self.call("vm_snapshot_ptr", ())?;
        let len = self.call("vm_snapshot_len", ())?;
        let encoded = self.view(ptr, len).and_then(|state| {
            if !state.starts_with(b"TRGDSK01") || state.len() < 20 {
                return Err(MachineError::CheckpointFormat);
            }
            Ok(checkpoint::encode_disk(
                &self.runtime_digest,
                self.store.data().disk.digest(),
                state,
            ))
        });
        self.call::<_, ()>("vm_snapshot_clear", ())?;
        encoded
    }

    /// Apply a disk overlay to a fresh boot before stepping guest instructions.
    pub fn restore_disk_checkpoint(&mut self, input: &[u8]) -> Result<(), MachineError> {
        let state = checkpoint::decode_disk(input, &self.runtime_digest, self.store.data().disk.digest())?;
        self.store.set_fuel(self.fuel)?;
        self.with_input(state, |machine, pointer, length| {
            let code = machine.call("vm_restore_disk_snapshot", (pointer, length))?;
            machine.check(code)
        })
    }

    pub(crate) fn prepare_template(mut self, output: &mut Vec<u8>) -> Result<(), MachineError> {
        // Mode 3 executes up to one million kernel instructions per operation.
        for _ in 0..2_000 {
            self.store.set_fuel(self.fuel)?;
            let code = self.call("vm_save_snapshot", 3_u32)?;
            self.check(code)?;
            let len: u32 = self.call("vm_snapshot_len", ())?;
            if len != 0 {
                let ptr = self.call("vm_snapshot_ptr", ())?;
                let state = self.view(ptr, len)?;
                if !state.starts_with(b"TRGARM26") {
                    return Err(MachineError::CheckpointFormat);
                }
                output.extend_from_slice(state);
                return Ok(());
            }
        }
        Err(MachineError::CheckpointFormat)
    }

    pub fn checkpoint(&mut self) -> Result<Vec<u8>, MachineError> {
        if self.metal.as_ref().is_some_and(metal::Metal::busy) {
            return Err(MachineError::ComputeBusy);
        }
        self.store.set_fuel(self.fuel)?;
        let code = self.call("vm_save_snapshot", 1_u32)?;
        self.check(code)?;
        let ptr = self.call("vm_snapshot_ptr", ())?;
        let len = self.call("vm_snapshot_len", ())?;
        let encoded = self.view(ptr, len).and_then(|state| {
            if state.is_empty() {
                return Err(MachineError::CheckpointFormat);
            }
            Ok(checkpoint::encode(
                &self.runtime_digest,
                self.store.data().disk.digest(),
                state,
            ))
        });
        self.call::<_, ()>("vm_snapshot_clear", ())?;
        encoded
    }
}

impl Machine {
    pub fn boot_observation(&mut self) -> Result<crate::BootObservation, MachineError> {
        if self.poisoned {
            return Err(MachineError::BootObservationExecution);
        }
        let version_two = self.has_export("vm_boot_observation_v2");
        let export = if version_two {
            "vm_boot_observation_v2"
        } else {
            "vm_boot_observation_v1"
        };
        if !version_two && !self.has_export(export) {
            return Ok(crate::BootObservation::not_supported());
        }
        if self
            .instance
            .get_typed_func::<(), i64>(&mut self.store, export)
            .is_err()
        {
            return Ok(crate::BootObservation::refused(
                crate::boot_observation::ObservationStatus::WrongSignature,
            ));
        }
        let saved_fuel = self.store.get_fuel().map_err(|_| MachineError::BootObservationFuel)?;
        self.store
            .set_fuel(self.fuel)
            .map_err(|_| MachineError::BootObservationFuel)?;
        let word = self
            .call::<_, i64>(export, ())
            .map_err(|_| MachineError::BootObservationExecution)?;
        self.store
            .set_fuel(saved_fuel)
            .map_err(|_| MachineError::BootObservationFuel)?;
        Ok(if version_two {
            crate::BootObservation::decode_v2(word)
        } else {
            crate::BootObservation::decode(word)
        })
    }
}

#[cfg(test)]
mod boot_observation_tests;

#[cfg(feature = "exception-retirement-observation")]
impl Machine {
    const EXCEPTION_RETIREMENT_FUEL_CAP: u64 = 1_000_000;

    fn exception_retirement_call_error(error: MachineError) -> MachineError {
        if let MachineError::Wasm(error) = error
            && error
                .downcast_ref::<wasmtime::Trap>()
                .is_some_and(|trap| matches!(trap, wasmtime::Trap::OutOfFuel))
        {
            MachineError::ExceptionRetirementOutOfFuel
        } else {
            MachineError::ExceptionRetirementExecution
        }
    }

    pub fn exception_retirement_observation(&mut self) -> Result<crate::ExceptionRetirementObservation, MachineError> {
        if self.poisoned {
            return Err(MachineError::ExceptionRetirementExecution);
        }
        let export = "vm_exception_retirement_word";
        if !self.has_export(export) {
            return Ok(Observation::missing_export());
        }
        if self
            .instance
            .get_typed_func::<(i32, i32), i64>(&mut self.store, export)
            .is_err()
        {
            return Ok(Observation::wrong_signature());
        }
        let saved_fuel = self
            .store
            .get_fuel()
            .map_err(|_| MachineError::ExceptionRetirementFuel)?;
        if self
            .store
            .set_fuel(self.fuel.min(Self::EXCEPTION_RETIREMENT_FUEL_CAP))
            .is_err()
        {
            let _ = self.store.set_fuel(saved_fuel);
            return Err(MachineError::ExceptionRetirementFuel);
        }
        let observed = (|| {
            let header = self
                .call::<_, i64>(export, (1, 0))
                .map_err(Self::exception_retirement_call_error)?;
            if let Some(refusal) = Observation::header_refusal(header) {
                return Ok(refusal);
            }
            let mut words = [0; 22];
            words[0] = header;
            for (index, word) in words.iter_mut().enumerate().skip(1) {
                *word = self
                    .call::<_, i64>(export, (1, index as i32))
                    .map_err(Self::exception_retirement_call_error)?;
            }
            Ok(Observation::decode(words))
        })();
        self.store
            .set_fuel(saved_fuel)
            .map_err(|_| MachineError::ExceptionRetirementFuel)?;
        observed
    }
}

#[cfg(test)]
mod exception_retirement_tests;
