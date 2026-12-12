use super::{STATE, check};
use crate::{Fault, GpuConfig, Machine};

#[unsafe(no_mangle)]
pub extern "C" fn vm_configure_metal(
    enabled: u32,
    p: u32,
    n: u32,
    shared_mib: u32,
    max_buffer: u64,
    x: u32,
    y: u32,
    z: u32,
    local_memory: u32,
    alignment: u32,
    grid: u32,
    binary_libraries: u32,
) -> i32 {
    check(|s| {
        if s.machine.is_some() || enabled > 1 {
            return Err(Fault::Device);
        }
        if enabled == 0 {
            s.gpu_config = None;
            return Ok(());
        }
        if !(1..=127).contains(&n) || binary_libraries > 1 {
            return Err(Fault::Device);
        }
        let label = std::str::from_utf8(s.input(p, n)?)
            .map_err(|_| Fault::Device)?
            .to_owned();
        let config = GpuConfig {
            label,
            shared_mib,
            max_buffer,
            threads: [x, y, z],
            local_memory,
            alignment,
            grid,
            binary_libraries: binary_libraries != 0,
        };
        config.validate()?;
        s.gpu_config = Some(config);
        Ok(())
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_metal_shm_ptr() -> u32 {
    STATE.with_borrow(|s| {
        s.machine
            .as_ref()
            .and_then(Machine::gpu_shared_memory)
            .map_or(0, |b| b.as_ptr() as u32)
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_metal_shm_len() -> u32 {
    STATE.with_borrow(|s| {
        s.machine
            .as_ref()
            .and_then(Machine::gpu_shared_memory)
            .map_or(0, |b| b.len() as u32)
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_metal_reset_gen() -> u32 {
    STATE.with_borrow(|s| s.machine.as_ref().map_or(0, Machine::gpu_reset_generation))
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_metal_has_pending_req() -> u32 {
    STATE.with_borrow(|s| u32::from(s.machine.as_ref().is_some_and(Machine::gpu_request_pending)))
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_metal_take_req() -> u32 {
    STATE.with_borrow_mut(|s| {
        s.machine
            .as_mut()
            .and_then(Machine::take_gpu_request)
            .map_or(0, |b| b.len() as u32)
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_metal_req_ptr() -> u32 {
    STATE.with_borrow(|s| {
        s.machine
            .as_ref()
            .and_then(Machine::current_gpu_request)
            .map_or(0, |b| b.as_ptr() as u32)
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_metal_response_capacity() -> u32 {
    STATE.with_borrow(|s| s.machine.as_ref().and_then(Machine::gpu_response_capacity).unwrap_or(0) as u32)
}
#[unsafe(no_mangle)]
pub extern "C" fn vm_metal_complete_req(id: u64, status: i32, arg0: u64, arg1: u64, p: u32, n: u32) -> i32 {
    check(|s| {
        if n > 1048576 {
            return Err(Fault::Device);
        }
        let extra = s.input(p, n)?.to_vec();
        s.machine
            .as_mut()
            .ok_or(Fault::Device)?
            .complete_gpu_request(id, status, (arg0, arg1), &extra)
    })
}
