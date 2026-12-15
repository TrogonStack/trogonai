use crate::air::AirError;
mod metal;
use crate::{Fault, Machine, network::Network, rom::Rom};
use std::{cell::RefCell, collections::BTreeMap};

#[derive(Default)]
struct Instance {
    buffers: BTreeMap<u32, Box<[u8]>>,
    disk: Option<Rom>,
    gpu_config: Option<crate::GpuConfig>,
    machine: Option<Machine>,
    preparing: Option<Machine>,
    network: Option<Network>,
    wisp_frame: Vec<u8>,
    compiled_metal: Vec<u8>,
    error: String,
    fault: Option<Fault>,
    console: Vec<u8>,
    checkpoint: Vec<u8>,
}

thread_local! { static STATE:RefCell<Instance>=RefCell::new(Instance::default()); }

impl Instance {
    // Drain boot output privately. The host repeats bounded batches until a
    // snapshot exists. No other ABI entry can step the machine between batches.
    fn prepare_template(&mut self) -> Result<(), Fault> {
        use crate::ram_clone::CloneGate;
        self.checkpoint.clear();
        if self.network.is_some() || self.fault.is_some() {
            return Err(Fault::Snapshot);
        }
        let mut machine = match self.preparing.take() {
            Some(machine) if self.machine.is_none() => machine,
            None => {
                let mut machine = self.machine.take().ok_or(Fault::Snapshot)?;
                if machine.cpu.retired != 0 || !matches!(machine.clone_gate, CloneGate::Ready) {
                    return Err(Fault::Snapshot);
                }
                machine.clone_gate = CloneGate::Seeking;
                machine
            }
            Some(_) => return Err(Fault::Snapshot),
        };
        for _ in 0..1_000_000 {
            if machine.cpu.mode.is_user() || (machine.cpu.idle && !machine.wake_from_interrupt()) {
                return Err(Fault::Snapshot);
            }
            machine.instruction()?;
            if matches!(machine.clone_gate, CloneGate::Parked) {
                machine.output.clear();
                self.checkpoint = machine.try_snapshot()?;
                self.checkpoint[..8].copy_from_slice(b"TRGARM26");
                return Ok(());
            }
            if machine.output.len() >= 65536 {
                machine.output.clear();
            }
        }
        self.preparing = Some(machine);
        Ok(())
    }

    fn input(&self, p: u32, n: u32) -> Result<&[u8], Fault> {
        if n == 0 {
            return Ok(&[]);
        }
        self.buffers
            .get(&p)
            .and_then(|b| b.get(..n as usize))
            .ok_or(Fault::Address(u64::from(p)))
    }
    fn install(&mut self, mut machine: Machine, restored: bool) -> Result<(), Fault> {
        if restored {
            if machine.gpu.as_ref().map(|gpu| &gpu.config) != self.gpu_config.as_ref() {
                return Err(Fault::Device);
            }
        } else if let Some(config) = &self.gpu_config {
            machine.configure_gpu(config.clone())?;
        }
        let disk = self
            .disk
            .as_ref()
            .or_else(|| self.machine.as_ref().and_then(|current| current.disk.as_ref()))
            .ok_or(Fault::Device)?;
        machine.block.bind_capacity(disk.size)?;
        machine.disk = self
            .disk
            .take()
            .or_else(|| self.machine.as_mut().and_then(|m| m.disk.take()));
        machine.set_network_link(false);
        self.network = None;
        self.wisp_frame.clear();
        self.machine = Some(machine);
        self.fault = None;
        self.console.clear();
        self.checkpoint.clear();
        Ok(())
    }
}

fn check(f: impl FnOnce(&mut Instance) -> Result<(), Fault>) -> i32 {
    STATE.with_borrow_mut(|s| match f(s) {
        Ok(()) => 0,
        Err(e) => {
            s.error = format!("{e:?}");
            -1
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_alloc(n: u32) -> u32 {
    let len = (n as usize).max(1);
    let mut data = Vec::new();
    if data.try_reserve_exact(len).is_err() {
        return 0;
    }
    data.resize(len, 0u8);
    let buffer = data.into_boxed_slice();
    let p = buffer.as_ptr() as u32;
    STATE.with_borrow_mut(|s| s.buffers.insert(p, buffer));
    p
}
#[unsafe(no_mangle)]
pub extern "C" fn wasm_dealloc(p: u32, _: u32) {
    STATE.with_borrow_mut(|s| s.buffers.remove(&p));
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_configure_disk(size: u64, chunk: u32, codec: u32, p: u32, n: u32) -> i32 {
    check(|s| {
        if s.machine.is_some() {
            return Err(Fault::Device);
        }
        s.disk = Some(Rom::new(size, chunk, codec, s.input(p, n)?)?);
        Ok(())
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_cold_boot(
    mib: u32,
    _epoch: f64,
    kp: u32,
    kn: u32,
    ip: u32,
    il: u32,
    gzip: u32,
    ap: u32,
    al: u32,
    sp: u32,
    sl: u32,
) -> i32 {
    check(|s| {
        let kernel = s.input(kp, kn)?;
        let mut machine = Machine::boot(kernel, mib)?;
        if kernel.get(56..60) == Some(b"ARM\x64") {
            let off = usize::try_from(machine.cpu.pc - machine.base).map_err(|_| Fault::Image)?;
            let needed = u64::from_le_bytes(kernel[16..24].try_into().map_err(|_| Fault::Image)?);
            let min = off
                .checked_add(kernel.len().max(usize::try_from(needed).map_err(|_| Fault::Image)?))
                .ok_or(Fault::Image)?;
            machine.boot_data(s.input(ip, il)?, gzip != 0, s.input(ap, al)?, s.input(sp, sl)?, min)?;
        }
        s.install(machine, false)
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_step_batch(budget: u32) -> u32 {
    STATE.with_borrow_mut(|s| {
        let Some(m) = &mut s.machine else { return 0 };
        let mut done = 0;
        while done < budget && s.fault.is_none() && m.output.len() < 65536 {
            if m.cpu.idle && !m.wake_from_interrupt() {
                break;
            }
            if let Err(fault) = m.instruction() {
                s.fault = Some(fault);
                s.error = format!("{fault:?}");
                break;
            }
            done += 1;
        }
        done
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_push_console_input(p: u32, n: u32) {
    let _ = check(|s| {
        let input = s.input(p, n)?.to_vec();
        s.machine.as_mut().ok_or(Fault::Device)?.console_input(&input);
        Ok(())
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_drain_console() -> u32 {
    STATE.with_borrow_mut(|s| {
        s.console = s.machine.as_mut().map(Machine::take_console).unwrap_or_default();
        s.console.len() as u32
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_console_ptr() -> u32 {
    STATE.with_borrow(|s| s.console.as_ptr() as u32)
}
/// Returns the faulting A64 instruction, or -1 when the current stop has no opcode.
#[unsafe(no_mangle)]
pub extern "C" fn vm_fault_instruction() -> i64 {
    STATE.with_borrow(|s| match &s.fault {
        Some(Fault::Instruction { op, .. }) => i64::from(*op),
        _ => -1,
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn vm_last_error_ptr() -> u32 {
    STATE.with_borrow(|s| s.error.as_ptr() as u32)
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_last_error_len() -> u32 {
    STATE.with_borrow(|s| s.error.len() as u32)
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_stats(p: u32) {
    let _ = check(|s| {
        let m = s.machine.as_ref().ok_or(Fault::Device)?;
        let reason = if s.fault.is_some() { 2 } else { u64::from(m.cpu.idle) };
        let words = [
            m.cpu.pc,
            m.cpu.retired,
            reason,
            u64::from(s.fault.is_some()),
            0,
            0,
            0,
            0,
        ];
        let buf = s
            .buffers
            .get_mut(&p)
            .and_then(|b| b.get_mut(..64))
            .ok_or(Fault::Address(p.into()))?;
        for (word, out) in words.into_iter().zip(buf.as_chunks_mut::<8>().0.iter_mut()) {
            out.copy_from_slice(&word.to_le_bytes());
        }
        Ok(())
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_save_snapshot(mode: u32) -> i32 {
    check(|s| {
        if mode == 3 {
            return s.prepare_template();
        }
        if !matches!(mode, 1 | 2) || s.fault.is_some() {
            return Err(Fault::Snapshot);
        }
        let machine = s.machine.as_mut().ok_or(Fault::Snapshot)?;
        if mode == 2 {
            s.checkpoint = machine.block.disk_snapshot();
            return Ok(());
        }
        if s.network
            .as_ref()
            .is_some_and(|network| network.busy() || machine.network_tx_pending())
        {
            return Err(Fault::Snapshot);
        }
        let parked = machine.park_for_clone()?;
        if let Some(network) = &mut s.network {
            if network.busy() || machine.network_tx_pending() {
                return Err(Fault::Snapshot);
            }
            network.exchange_names(&mut machine.net.names);
            let snapshot = machine.try_snapshot();
            network.exchange_names(&mut machine.net.names);
            s.checkpoint = snapshot?;
        } else {
            s.checkpoint = machine.try_snapshot()?;
        }
        if parked {
            s.checkpoint[..8].copy_from_slice(b"TRGARM26");
        }
        Ok(())
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_snapshot_ptr() -> u32 {
    STATE.with_borrow(|s| s.checkpoint.as_ptr() as u32)
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_snapshot_len() -> u32 {
    STATE.with_borrow(|s| s.checkpoint.len() as u32)
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_snapshot_clear() {
    STATE.with_borrow_mut(|s| s.checkpoint = Vec::new());
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_restore_snapshot(p: u32, n: u32) -> i32 {
    check(|s| {
        let m = Machine::restore(s.input(p, n)?)?;
        if m.board_clock == crate::board_clock::BoardClockSource::DarwinGenericOneGhz {
            return Err(Fault::Snapshot);
        }
        s.install(m, true)
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_restore_clone(p: u32, n: u32, epoch_us: u64, sp: u32, sn: u32) -> i32 {
    use zeroize::{Zeroize, Zeroizing};
    check(|s| {
        let mut seed = Zeroizing::new([0_u8; 32]);
        let input = s.buffers.get_mut(&sp).ok_or(Fault::Snapshot)?;
        if sn != 32 || input.len() != 32 || s.machine.is_some() {
            input.zeroize();
            return Err(Fault::Snapshot);
        }
        seed.copy_from_slice(input);
        input.zeroize();
        let machine = Machine::decode_state(s.input(p, n)?, true)?;
        s.install(machine, true)?;
        // A failed resume must never leave a step-able machine in this instance.
        let mut machine = s.machine.take().ok_or(Fault::Snapshot)?;
        machine.resume_clone(epoch_us, seed)?;
        s.machine = Some(machine);
        Ok(())
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_restore_disk_snapshot(p: u32, n: u32) -> i32 {
    check(|s| {
        let bytes = s.input(p, n)?.to_vec();
        let machine = s.machine.as_mut().ok_or(Fault::Snapshot)?;
        if machine.cpu.retired != 0 || s.network.is_some() {
            return Err(Fault::Snapshot);
        }
        machine.block.restore_disk_snapshot(&bytes)
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_destroy() {
    STATE.with_borrow_mut(|s| *s = Instance::default());
}

#[unsafe(no_mangle)]
pub extern "C" fn vm_net_set_connected(connected: u32) {
    let _ = check(|s| {
        let machine = s.machine.as_mut().ok_or(Fault::Device)?;
        match connected {
            0 => {
                if let Some(mut network) = s.network.take() {
                    network.exchange_names(&mut machine.net.names);
                }
                s.wisp_frame.clear();
            }
            1 if s.network.is_none() => {
                let mut network = Network::new(machine.cpu.counter())?;
                network.exchange_names(&mut machine.net.names);
                s.network = Some(network);
            }
            1 => {}
            _ => return Err(Fault::Device),
        }
        machine.set_network_link(connected != 0);
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn vm_net_poll(elapsed_ms: f64) {
    STATE.with_borrow_mut(|s| {
        let (Some(machine), Some(network)) = (&mut s.machine, &mut s.network) else {
            return;
        };
        for _ in 0..64 {
            if !network.can_receive() {
                break;
            }
            let Some(frame) = machine.take_tx_frame() else { break };
            network.receive(frame);
        }
        network.poll(elapsed_ms);
        while let Some(frame) = network.guest_output().front() {
            match machine.receive_frame(frame) {
                Ok(true) => {
                    network.guest_output().pop_front();
                }
                Ok(false) => break,
                Err(fault) => {
                    s.error = format!("{fault:?}");
                    s.fault = Some(fault);
                    break;
                }
            }
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn vm_net_drain_wisp() -> u32 {
    STATE.with_borrow_mut(|s| {
        s.wisp_frame = s
            .network
            .as_mut()
            .and_then(|n| n.outbound.pop_front())
            .unwrap_or_default();
        s.wisp_frame.len() as u32
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_net_wisp_ptr() -> u32 {
    STATE.with_borrow(|s| s.wisp_frame.as_ptr() as u32)
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_net_stream_rx_room(stream: u32) -> i32 {
    STATE.with_borrow(|s| s.network.as_ref().map_or(-1, |net| net.room(stream)))
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_net_push_wisp(pointer: u32, len: u32) {
    let _ = check(|s| {
        if len > 65536 {
            return Err(Fault::Device);
        }
        let data = s.input(pointer, len)?.to_vec();
        s.network.as_mut().ok_or(Fault::Device)?.push(&data);
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn vm_metal_list_metallib_kernels(pointer: u32, len: u32) -> i32 {
    STATE.with_borrow_mut(|s| {
        let parsed = s
            .input(pointer, len)
            .ok()
            .and_then(|input| crate::metallib::MetalLibrary::parse(input).ok());
        let Some(library) = parsed else {
            s.compiled_metal.clear();
            return -1;
        };
        let mut names = Vec::new();
        for kernel in library.kernels() {
            names.extend(kernel.name().as_bytes());
            names.push(0);
        }
        s.compiled_metal = names;
        s.compiled_metal.len() as i32
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_metal_compile_out_ptr() -> u32 {
    STATE.with_borrow(|s| s.compiled_metal.as_ptr() as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn vm_metal_compile_metallib(
    lp: u32,
    ln: u32,
    np: u32,
    nn: u32,
    x: u32,
    y: u32,
    z: u32,
    cp: u32,
    cn: u32,
    dynamic_bytes: u32,
) -> i32 {
    STATE.with_borrow_mut(|s| {
        let result = (|| {
            if dynamic_bytes != 0 || s.input(cp, cn).map_err(|_| AirError::Invalid)? != [0u8; 4] {
                return Err(AirError::Unsupported);
            }
            let bytes = s.input(lp, ln).map_err(|_| AirError::Invalid)?;
            let library = crate::metallib::MetalLibrary::parse(bytes).map_err(|_| AirError::Invalid)?;
            let name =
                std::str::from_utf8(s.input(np, nn).map_err(|_| AirError::Invalid)?).map_err(|_| AirError::Invalid)?;
            let kernel = library.kernel(name).ok_or(AirError::Invalid)?;
            crate::air::translate(kernel.bitcode(), name, [x, y, z])
        })();
        match result {
            Ok(spec) => {
                s.compiled_metal = spec;
                s.compiled_metal.len() as i32
            }
            Err(error) => {
                s.compiled_metal.clear();
                match error {
                    AirError::Unsupported => -95,
                    AirError::Invalid => -22,
                    AirError::Limit => -7,
                }
            }
        }
    })
}

#[cfg(test)]
mod boot_entropy_tests;
#[cfg(test)]
mod disk_snapshot_tests;
#[cfg(test)]
mod ram_clone_tests;

#[cfg(feature = "boot-observation")]
#[unsafe(no_mangle)]
pub extern "C" fn vm_boot_observation_v1() -> i64 {
    STATE.with_borrow(|state| {
        state
            .machine
            .as_ref()
            .map_or_else(crate::boot_observation::unavailable, crate::boot_observation::observe)
    })
}

#[cfg(all(feature = "boot-observation", test))]
#[test]
fn boot_observation_abi_preserves_synthetic_instance_state() -> Result<(), Fault> {
    STATE.with_borrow_mut(|state| {
        state.machine = Some(crate::boot_observation::synthetic_observation_machine()?);
        state.error = "SYNTHETIC_ERROR_SENTINEL".into();
        state.fault = Some(Fault::Device);
        state.console = b"SYNTHETIC_CONSOLE_SENTINEL".to_vec();
        state.checkpoint = b"SYNTHETIC_CHECKPOINT_SENTINEL".to_vec();
        Ok(())
    })?;
    let before = STATE.with_borrow(|state| state.machine.as_ref().map(Machine::snapshot));
    assert_eq!(vm_boot_observation_v1().to_le_bytes(), [1, 2, 2, 2, 0, 0, 0, 0]);
    STATE.with_borrow(|state| {
        assert_eq!(state.error, "SYNTHETIC_ERROR_SENTINEL");
        assert!(matches!(state.fault, Some(Fault::Device)));
        assert_eq!(state.console, b"SYNTHETIC_CONSOLE_SENTINEL");
        assert_eq!(state.checkpoint, b"SYNTHETIC_CHECKPOINT_SENTINEL");
        assert_eq!(state.machine.as_ref().map(Machine::snapshot), before);
    });
    vm_destroy();
    let unavailable = vm_boot_observation_v1().to_le_bytes();
    assert_eq!(unavailable, [1, 0, 0, 0, 1, 1, 0, 0]);
    Ok(())
}

#[cfg(feature = "boot-observation-v2")]
#[unsafe(no_mangle)]
pub extern "C" fn vm_boot_observation_v2() -> i64 {
    STATE.with_borrow(|state| {
        state.machine.as_ref().map_or_else(
            crate::boot_observation::unavailable_v2,
            crate::boot_observation::observe_v2,
        )
    })
}

#[cfg(all(feature = "boot-observation-v2", test))]
#[test]
fn v2_abi_preserves_machine_error_fault_console_and_checkpoint() -> Result<(), Fault> {
    STATE.with_borrow_mut(|state| {
        state.machine = Some(crate::boot_observation::synthetic_observation_machine()?);
        state.error = "SYNTHETIC_ERROR_SENTINEL".into();
        state.fault = Some(Fault::Device);
        state.console = b"SYNTHETIC_CONSOLE_SENTINEL".to_vec();
        state.checkpoint = b"SYNTHETIC_CHECKPOINT_SENTINEL".to_vec();
        Ok(())
    })?;
    let before = STATE.with_borrow(|state| state.machine.as_ref().map(Machine::snapshot));
    assert_eq!(&vm_boot_observation_v2().to_le_bytes()[..6], &[2, 2, 2, 2, 0, 0]);
    STATE.with_borrow(|state| {
        assert_eq!(state.error, "SYNTHETIC_ERROR_SENTINEL");
        assert!(matches!(state.fault, Some(Fault::Device)));
        assert_eq!(state.console, b"SYNTHETIC_CONSOLE_SENTINEL");
        assert_eq!(state.checkpoint, b"SYNTHETIC_CHECKPOINT_SENTINEL");
        assert_eq!(state.machine.as_ref().map(Machine::snapshot), before);
    });
    vm_destroy();
    assert_eq!(vm_boot_observation_v2().to_le_bytes(), [2, 0, 0, 0, 1, 1, 0, 1]);
    Ok(())
}
