mod commands;
mod protocol;
pub use protocol::{ComputeProtocol, ComputeReply};
mod config;
mod snapshot;
use crate::{
    Fault,
    virtio_pci::{GPU, Transport},
    virtqueue::{Chain, length},
};
use commands::{Command, Resources};
pub use config::GpuConfig;

const SHM_BASE: u64 = 0x80_0000_0000;
const SHM_WINDOW: u64 = 0x40_0000_0000;
const MAX_REQUEST: usize = (32 << 20) + 40;
const MAX_EXTRA: usize = 1 << 20;

struct Pending {
    chain: Chain,
    cmd: Command,
    id: u64,
    wire: Vec<u8>,
    taken: bool,
    out: usize,
}

impl crate::Machine {
    pub fn configure_gpu(&mut self, config: GpuConfig) -> Result<(), Fault> {
        if self.gpu.is_some() {
            return Err(Fault::Device);
        }
        self.gpu = Some(GpuDevice::new(config)?);
        Ok(())
    }
    pub fn gpu_busy(&self) -> bool {
        self.gpu.as_ref().is_some_and(|g| g.pending_work(self.base, &self.ram))
    }
    pub fn gpu_request_pending(&self) -> bool {
        self.gpu.as_ref().is_some_and(GpuDevice::available)
    }
    pub fn take_gpu_request(&mut self) -> Option<&[u8]> {
        self.gpu.as_mut()?.take_request()
    }
    pub fn current_gpu_request(&self) -> Option<&[u8]> {
        self.gpu.as_ref()?.request()
    }
    pub fn gpu_response_capacity(&self) -> Option<usize> {
        let pending = self.gpu.as_ref()?.pending.as_ref()?;
        pending.taken.then_some((pending.out - 32).min(MAX_EXTRA))
    }
    pub fn gpu_reset_generation(&self) -> u32 {
        self.gpu.as_ref().map_or(0, GpuDevice::reset_generation)
    }
    pub fn gpu_shared_memory(&self) -> Option<&[u8]> {
        Some(self.gpu.as_ref()?.shared())
    }
    pub fn gpu_shared_memory_mut(&mut self) -> Option<&mut [u8]> {
        Some(self.gpu.as_mut()?.shared_mut())
    }
    pub fn complete_gpu_request(&mut self, id: u64, status: i32, args: (u64, u64), extra: &[u8]) -> Result<(), Fault> {
        let device = self.gpu.as_mut().ok_or(Fault::Device)?;
        device.complete(self.base, &mut self.ram, id, status, args, extra)?;
        self.gic.set_level(38, device.irq_asserted());
        Ok(())
    }
}
pub(crate) struct GpuDevice {
    pub config: GpuConfig,
    pci: Transport<2>,
    shm: Vec<u8>,
    shm_bar: u64,
    generation: u32,
    resources: Resources,
    pending: Option<Pending>,
    sequence: u64,
}
impl GpuDevice {
    pub fn new(config: GpuConfig) -> Result<Self, Fault> {
        config.validate()?;
        let mut shm = Vec::new();
        shm.try_reserve_exact(config.shared_bytes())
            .map_err(|_| Fault::Device)?;
        shm.resize(config.shared_bytes(), 0);
        Ok(Self {
            config,
            pci: Default::default(),
            shm,
            shm_bar: 0,
            generation: 0,
            resources: Default::default(),
            pending: None,
            sequence: 0,
        })
    }
    pub fn irq_asserted(&self) -> bool {
        self.pci.irq_asserted()
    }
    pub fn busy(&self) -> bool {
        self.pending.is_some() || self.resources.busy()
    }
    pub fn pending_work(&self, base: u64, ram: &[u8]) -> bool {
        self.busy() || (self.pci.usable(0) && self.pci.queues[0].pending(base, ram).is_ok_and(|n| n != 0))
    }
    fn shm_mask(&self) -> u64 {
        !(self.shm.len().next_power_of_two() as u64 - 1)
    }
    pub fn pci_read(&self, offset: u64, size: usize) -> u64 {
        let reg = (offset & 4095) as usize;
        let bar = self.shm_bar | 0xc;
        let shm_len = self.shm.len() as u32;
        let mut cap = [0; 24];
        cap[..6].copy_from_slice(&[9, 0, 24, 8, 4, 0]);
        cap[12..16].copy_from_slice(&shm_len.to_le_bytes());
        let mut bytes = [0; 8];
        for (i, b) in bytes[..size].iter_mut().enumerate() {
            *b = match reg + i {
                0xa => 2,
                0x75 => 0x88,
                a @ 0x20..=0x27 => bar.to_le_bytes()[a - 0x20],
                a @ 0x88..=0x9f => cap[a - 0x88],
                _ => self.pci.pci_read(&GPU, offset + i as u64, 1) as u8,
            };
        }
        u64::from_le_bytes(bytes)
    }
    pub fn pci_write(&mut self, offset: u64, size: usize, value: u64) {
        self.pci.pci_write(&GPU, offset, size, value);
        let reg = (offset & 4095) as usize;
        let mut bar = self.shm_bar.to_le_bytes();
        for (i, b) in value.to_le_bytes().iter().enumerate().take(size) {
            if (0x20..0x28).contains(&(reg + i)) {
                bar[reg + i - 0x20] = *b;
            }
        }
        self.shm_bar = u64::from_le_bytes(bar) & self.shm_mask();
    }
    pub fn bar_offset(&self, addr: u64, size: usize) -> Option<u64> {
        self.pci.bar_offset(addr, size)
    }
    pub fn shared_offset(&self, addr: u64, size: usize) -> Option<usize> {
        let base = self.shm_bar;
        if self.pci.pci_command & 2 == 0
            || base < SHM_BASE
            || base.checked_add(self.shm.len() as u64)? > SHM_BASE + SHM_WINDOW
        {
            return None;
        }
        let off = usize::try_from(addr.checked_sub(base)?).ok()?;
        (off.checked_add(size)? <= self.shm.len()).then_some(off)
    }
    pub fn shared(&self) -> &[u8] {
        &self.shm
    }
    pub fn shared_mut(&mut self) -> &mut [u8] {
        &mut self.shm
    }
    pub fn bar_read(&mut self, off: u64, size: usize) -> u64 {
        self.pci.bar_read(off, size, GPU.features, &self.config.registers())
    }
    pub fn bar_write(&mut self, off: u64, size: usize, value: u64, base: u64, ram: &mut [u8]) {
        if off == 20 && size == 1 && value == 0 {
            self.pending = None;
            self.resources = Default::default();
            self.shm.fill(0);
            self.generation = self.generation.wrapping_add(1);
        }
        if self.pci.bar_write(off, size, value, GPU.features, base, ram.len()) == Some(0)
            && self.process(base, ram).is_err()
        {
            self.pci.needs_reset();
        }
    }
    fn process(&mut self, base: u64, ram: &mut [u8]) -> Result<(), Fault> {
        if !self.pci.usable(0) || self.pending.is_some() {
            return Ok(());
        }
        let count = self.pci.queues[0].pending(base, ram)?;
        for _ in 0..count {
            let chain = self.pci.queues[0].front(base, ram)?.ok_or(Fault::Device)?;
            let split = chain.buffers.iter().position(|d| d.writable).ok_or(Fault::Device)?;
            let (read, write) = chain.buffers.split_at(split);
            if write.iter().any(|d| !d.writable) {
                return Err(Fault::Device);
            }
            let out = write.iter().fold(0usize, |a, d| a.saturating_add(d.buffer.len()));
            if out < 32 {
                return Err(Fault::Device);
            }
            let mut input = Vec::with_capacity(length(read, MAX_REQUEST)?);
            for d in read {
                input.extend_from_slice(&ram[d.buffer.clone()]);
            }
            match self.resources.prepare(&input, &self.config) {
                Ok(mut cmd) => {
                    if let Some((op, handle, payload)) = cmd.host.take() {
                        self.sequence = self.sequence.checked_add(1).ok_or(Fault::Device)?;
                        let id = self.sequence;
                        let mut wire = id.to_le_bytes().to_vec();
                        wire.extend(op.to_le_bytes());
                        wire.extend([0; 4]);
                        wire.extend(handle.to_le_bytes());
                        wire.extend(payload);
                        self.pending = Some(Pending {
                            chain,
                            cmd,
                            id,
                            wire,
                            taken: false,
                            out,
                        });
                        return Ok(());
                    }
                    self.respond(chain, ram, cmd, 0, None, out)?;
                }
                Err(status) => self.respond(chain, ram, Command::plain(commands::Effect::None), status, None, out)?,
            }
        }
        Ok(())
    }

    fn respond(
        &mut self,
        chain: Chain,
        ram: &mut [u8],
        cmd: Command,
        status: i32,
        host: Option<(u64, u64, &[u8])>,
        out: usize,
    ) -> Result<(), Fault> {
        let (a, b, extra) = host.unwrap_or((0, 0, &cmd.extra));
        let code = if extra.len() > MAX_EXTRA || extra.len() > out - 32 {
            -28
        } else {
            status
        };
        let mut response = code.to_le_bytes().to_vec();
        let extra = if code == 0 || code == status {
            extra
                .get(..extra.len().min(out - 32).min(MAX_EXTRA))
                .ok_or(Fault::Device)?
        } else {
            &[]
        };
        response.extend((extra.len() as u32).to_le_bytes());
        response.extend((if code == 0 { cmd.handle } else { 0 }).to_le_bytes());
        response.extend(
            (if code == 0 {
                if cmd.arg0 == 0 { a } else { cmd.arg0 }
            } else {
                0
            })
            .to_le_bytes(),
        );
        response.extend(
            (if code == 0 {
                if cmd.arg1 == 0 { b } else { cmd.arg1 }
            } else {
                0
            })
            .to_le_bytes(),
        );
        response.extend(extra);
        if code == 0 {
            self.resources.apply(cmd.effect, &mut self.shm);
        }
        let mut slice = response.as_slice();
        for d in chain.buffers.iter().filter(|d| d.writable) {
            let n = slice.len().min(d.buffer.len());
            ram[d.buffer.start..d.buffer.start + n].copy_from_slice(&slice[..n]);
            slice = &slice[n..];
            if slice.is_empty() {
                break;
            }
        }
        self.pci.isr |= u8::from(self.pci.queues[0].complete(ram, chain, response.len() as u32));
        Ok(())
    }

    pub fn reset_generation(&self) -> u32 {
        self.generation
    }
    pub fn available(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| !p.taken)
    }
    pub fn take_request(&mut self) -> Option<&[u8]> {
        let p = self.pending.as_mut()?;
        if p.taken {
            return None;
        }
        p.taken = true;
        Some(&p.wire)
    }
    pub fn request(&self) -> Option<&[u8]> {
        self.pending.as_ref().filter(|p| p.taken).map(|p| p.wire.as_slice())
    }
    pub fn complete(
        &mut self,
        base: u64,
        ram: &mut [u8],
        id: u64,
        status: i32,
        args: (u64, u64),
        extra: &[u8],
    ) -> Result<(), Fault> {
        if extra.len() > MAX_EXTRA || self.pending.as_ref().is_none_or(|p| p.id != id || !p.taken) {
            return Err(Fault::Device);
        }
        let pending = self.pending.take().ok_or(Fault::Device)?;
        self.respond(
            pending.chain,
            ram,
            pending.cmd,
            status,
            Some((args.0, args.1, extra)),
            pending.out,
        )?;
        self.process(base, ram)
    }
}
