#[cfg(target_arch = "wasm32")]
mod abi;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "abi/mod.rs"]
mod abi_tests;
mod access;
pub mod air;
mod board_clock;
#[cfg(test)]
mod board_clock_tests;
#[cfg(any(target_arch = "wasm32", test))]
mod boot_tree;
#[cfg(any(target_arch = "wasm32", test))]
mod clone_checkpoint;
mod comparator;
mod constants;
mod cpu;
mod cpu_state;
mod debug;
mod debug_registers;
mod exclusive;
mod float;
mod gic;
mod image;
pub mod metallib;
mod mmu;
#[cfg(any(target_arch = "wasm32", test))]
mod network;
#[cfg(test)]
mod physical_read_tests;
mod processor_mode;
#[cfg(any(target_arch = "wasm32", test))]
mod ram_clone;
mod reservation;
mod rom;
mod simd;
mod snapshot;
#[cfg(test)]
mod telemetry;
mod timer;
mod timer_state;
mod translation_registers;
mod uart;
mod virtio_block;
mod virtio_gpu;
mod virtio_net;
mod virtio_pci;
mod virtqueue;
mod wait_kind;

pub use access::Access;
use std::collections::VecDeque;
pub use virtio_gpu::GpuConfig;

#[derive(Clone, Copy, Debug)]
pub enum Fault {
    Image,
    Address(u64),
    Translation { address: u64, access: Access, fsc: u8 },
    Debug { address: u64, access: Access },
    SoftwareStep,
    SystemTrap(u64),
    Instruction { pc: u64, op: u32 },
    Snapshot,
    Device,
}

pub struct Machine {
    cpu: cpu::Cpu,
    base: u64,
    ram: Vec<u8>,
    instruction_memo: mmu::InstructionTranslationMemo,
    input: VecDeque<u8>,
    output: Vec<u8>,
    disk: Option<rom::Rom>,
    block: virtio_block::BlockDevice,
    net: virtio_net::NetDevice,
    gpu: Option<virtio_gpu::GpuDevice>,
    gic: gic::Gic,
    uart: uart::Uart,
    board_clock: board_clock::BoardClockSource,
    #[cfg(any(target_arch = "wasm32", test))]
    clone_gate: ram_clone::CloneGate,
}

pub use constants::UART;

impl Machine {
    pub fn attach_read_only_disk(
        &mut self,
        bytes: u64,
        chunk_bytes: u32,
        compression: u32,
        bitmap: &[u8],
    ) -> Result<(), Fault> {
        let rom = rom::Rom::new(bytes, chunk_bytes, compression, bitmap)?;
        self.block.bind_capacity(bytes)?;
        self.disk = Some(rom);
        Ok(())
    }

    pub fn boot(image: &[u8], memory_mib: u32) -> Result<Self, Fault> {
        if !(1..=1024).contains(&memory_mib) {
            return Err(Fault::Image);
        }
        let image = image::load(image, memory_mib as usize * 1024 * 1024)?;
        let cpu = cpu::Cpu {
            pc: image.entry,
            daif: 15,
            os_lock: true,
            sctlr: 0x30d0_0800,
            sp: image.base.checked_add(image.ram.len() as u64).ok_or(Fault::Image)?,
            ..Default::default()
        };
        Ok(Self {
            cpu,
            base: image.base,
            ram: image.ram,
            instruction_memo: Default::default(),
            input: VecDeque::new(),
            output: Vec::new(),
            disk: None,
            block: Default::default(),
            net: Default::default(),
            gpu: None,
            gic: Default::default(),
            uart: Default::default(),
            board_clock: Default::default(),
            #[cfg(any(target_arch = "wasm32", test))]
            clone_gate: Default::default(),
        })
    }

    fn ram_range(&self, addr: u64, count: usize) -> Result<std::ops::Range<usize>, Fault> {
        let pos = addr
            .checked_sub(self.base)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(Fault::Address(addr))?;
        let end = pos
            .checked_add(count)
            .filter(|end| *end <= self.ram.len())
            .ok_or(Fault::Address(addr))?;
        Ok(pos..end)
    }

    fn physical_read(&mut self, addr: u64, count: usize) -> Result<u64, Fault> {
        if !matches!(count, 1 | 2 | 4 | 8) {
            return Err(Fault::Address(addr));
        }
        if (virtio_pci::BAR_WINDOW + virtio_pci::BAR_WINDOW_BYTES..rom::DISK_BASE).contains(&addr) {
            return self.ram_read(addr, count);
        }
        self.device_read(addr, count)
    }

    /// True when a four-byte span is inside the generic RAM window that
    /// `physical_read` already serves without device dispatch.
    fn proven_instruction_ram(addr: u64, count: usize) -> bool {
        count == 4
            && (virtio_pci::BAR_WINDOW + virtio_pci::BAR_WINDOW_BYTES..rom::DISK_BASE).contains(&addr)
            && addr.checked_add(count as u64).is_some_and(|end| end <= rom::DISK_BASE)
    }

    fn ram_read(&self, addr: u64, count: usize) -> Result<u64, Fault> {
        let bytes = &self.ram[self.ram_range(addr, count)?];
        Ok(match count {
            1 => u64::from(bytes[0]),
            2 => u64::from(u16::from_le_bytes(bytes.try_into().map_err(|_| Fault::Address(addr))?)),
            4 => u64::from(u32::from_le_bytes(bytes.try_into().map_err(|_| Fault::Address(addr))?)),
            8 => u64::from_le_bytes(bytes.try_into().map_err(|_| Fault::Address(addr))?),
            _ => return Err(Fault::Address(addr)),
        })
    }

    #[inline(never)]
    fn device_read(&mut self, addr: u64, count: usize) -> Result<u64, Fault> {
        #[cfg(test)]
        physical_read_tests::record_device_dispatch();
        if gic::Gic::contains(addr) {
            self.sync_interrupt_lines();
            return self.gic.read_mmio(addr, count);
        }
        if self.disk.is_some() {
            if let Some(offset) = addr
                .checked_sub(virtio_pci::ECAM)
                .filter(|v| *v < virtio_pci::ECAM_BYTES)
            {
                if offset & !4095 == virtio_pci::NET_FUNCTION {
                    return Ok(self.net.pci_read(offset, count));
                }
                if offset & !4095 == virtio_pci::GPU_FUNCTION
                    && let Some(gpu) = &self.gpu
                {
                    return Ok(gpu.pci_read(offset, count));
                }
                return Ok(self.block.pci_read(offset, count));
            }
            if let Some(gpu) = &mut self.gpu {
                if let Some(offset) = gpu.shared_offset(addr, count) {
                    return Ok(virtio_pci::field(gpu.shared(), offset, count));
                }
                if let Some(offset) = gpu.bar_offset(addr, count) {
                    if self.net.bar_offset(addr, count).is_some() || self.block.bar_offset(addr, count).is_some() {
                        return Err(Fault::Device);
                    }
                    let value = gpu.bar_read(offset, count);
                    self.gic.set_level(38, gpu.irq_asserted());
                    return Ok(value);
                }
            }
            match (self.net.bar_offset(addr, count), self.block.bar_offset(addr, count)) {
                (Some(_), Some(_)) => return Err(Fault::Device),
                (Some(offset), None) => {
                    let value = self.net.bar_read(offset, count);
                    self.gic.set_level(37, self.net.irq_asserted());
                    return Ok(value);
                }
                (None, Some(offset)) => {
                    let value = self.block.bar_read(offset, count);
                    self.gic.set_level(36, self.block.irq_asserted());
                    return Ok(value);
                }
                (None, None) => {}
            }
        }
        if let Some(offset) = addr.checked_sub(rom::DISK_BASE)
            && let Some(disk) = &mut self.disk
            && offset < disk.size
        {
            let mut word = [0; 8];
            for (i, b) in word[..count].iter_mut().enumerate() {
                *b = disk.byte(offset + i as u64)?;
            }
            return Ok(u64::from_le_bytes(word));
        }
        if (UART..UART + 0x1000).contains(&addr) {
            return self.uart_read(addr - UART, count);
        }
        self.ram_read(addr, count)
    }

    fn physical_write(&mut self, addr: u64, count: usize, value: u64) -> Result<(), Fault> {
        if !matches!(count, 1 | 2 | 4 | 8) {
            return Err(Fault::Address(addr));
        }
        if gic::Gic::contains(addr) {
            return self.gic.write_mmio(addr, count, value);
        }
        if let Some(disk) = &mut self.disk {
            if let Some(offset) = addr
                .checked_sub(virtio_pci::ECAM)
                .filter(|v| *v < virtio_pci::ECAM_BYTES)
            {
                if offset & !4095 == virtio_pci::NET_FUNCTION {
                    self.net.pci_write(offset, count, value);
                    return Ok(());
                }
                if offset & !4095 == virtio_pci::GPU_FUNCTION
                    && let Some(gpu) = &mut self.gpu
                {
                    gpu.pci_write(offset, count, value);
                    return Ok(());
                }
                self.block.pci_write(offset, count, value);
                return Ok(());
            }
            if let Some(gpu) = &mut self.gpu {
                if let Some(offset) = gpu.shared_offset(addr, count) {
                    gpu.shared_mut()[offset..offset + count].copy_from_slice(&value.to_le_bytes()[..count]);
                    return Ok(());
                }
                if let Some(offset) = gpu.bar_offset(addr, count) {
                    if self.net.bar_offset(addr, count).is_some() || self.block.bar_offset(addr, count).is_some() {
                        return Err(Fault::Device);
                    }
                    gpu.bar_write(offset, count, value, self.base, &mut self.ram);
                    self.gic.set_level(38, gpu.irq_asserted());
                    return Ok(());
                }
            }
            match (self.net.bar_offset(addr, count), self.block.bar_offset(addr, count)) {
                (Some(_), Some(_)) => return Err(Fault::Device),
                (Some(offset), None) => {
                    self.net.bar_write(offset, count, value, self.base, self.ram.len());
                    self.gic.set_level(37, self.net.irq_asserted());
                    return Ok(());
                }
                (None, Some(offset)) => {
                    self.block
                        .bar_write(offset, count, value, self.base, &mut self.ram, disk);
                    self.gic.set_level(36, self.block.irq_asserted());
                    return Ok(());
                }
                (None, None) => {}
            }
        }
        if (UART..UART + 0x1000).contains(&addr) {
            return self.uart_write(addr - UART, count, value);
        }
        let range = self.ram_range(addr, count)?;
        self.ram[range].copy_from_slice(&value.to_le_bytes()[..count]);
        if self.cpu.reservation.is_some_and(|r| r.overlaps(addr, count)) {
            self.cpu.reservation = None;
        }
        Ok(())
    }

    pub fn console_input(&mut self, input: &[u8]) {
        self.input.extend(input.iter().copied());
        if !input.is_empty() {
            self.uart
                .reset_timeout(self.cpu.counter(), self.input.len(), self.board_clock);
            self.cpu.resume();
        }
    }

    pub fn take_console(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }
}

pub use virtio_gpu::{ComputeProtocol, ComputeReply};

#[cfg(all(feature = "boot-observation", any(target_arch = "wasm32", test)))]
mod boot_observation;

#[cfg(all(feature = "boot-observation", any(target_arch = "wasm32", test)))]
mod observation_policy;
#[cfg(all(feature = "boot-observation", any(target_arch = "wasm32", test)))]
mod observation_refusal;

#[cfg(test)]
mod ram_clone_tests;
