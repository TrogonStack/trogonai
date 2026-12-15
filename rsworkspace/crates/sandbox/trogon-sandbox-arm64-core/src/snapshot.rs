mod constants;

use constants::{DARWIN_MAGIC, LEGACY_MAGIC, PAGE};

use crate::{
    Fault, Machine,
    board_clock::BoardClockSource,
    cpu::{Cpu, WaitKind},
    processor_mode::Mode,
};

fn take<'a>(source: &mut &'a [u8], len: usize) -> Result<&'a [u8], Fault> {
    let (value, tail) = source.split_at_checked(len).ok_or(Fault::Snapshot)?;
    *source = tail;
    Ok(value)
}
fn word(source: &mut &[u8]) -> Result<u64, Fault> {
    Ok(u64::from_le_bytes(
        take(source, 8)?.try_into().map_err(|_| Fault::Snapshot)?,
    ))
}
fn size(source: &mut &[u8]) -> Result<usize, Fault> {
    usize::try_from(word(source)?).map_err(|_| Fault::Snapshot)
}
fn put(dst: &mut Vec<u8>, n: u64) {
    dst.extend_from_slice(&n.to_le_bytes());
}

impl Machine {
    /// Captures a resumable machine after the guest releases its compute resources.
    pub fn try_snapshot(&self) -> Result<Vec<u8>, Fault> {
        if self.gpu_busy() {
            return Err(Fault::Snapshot);
        }
        Ok(self.snapshot())
    }

    pub fn snapshot(&self) -> Vec<u8> {
        let mut result = self.board_clock.snapshot_magic().to_vec();
        for value in [
            self.base,
            self.ram.len() as u64,
            self.cpu.pc,
            self.cpu.sp,
            self.cpu.retired,
            u64::from(self.cpu.flags),
            u64::from(self.cpu.idle),
            u64::from(self.cpu.daif),
            self.cpu.sctlr,
            self.cpu.cpacr,
            self.cpu.vbar,
            self.cpu.elr,
            self.cpu.spsr,
            self.cpu.esr,
            self.cpu.far,
            self.cpu.translation.ttbr[0],
            self.cpu.translation.ttbr[1],
            self.cpu.translation.tcr,
            self.cpu.translation.mair,
            self.cpu.csselr,
            u64::from(self.cpu.os_lock),
            self.cpu.tpidr_el0,
            self.cpu.tpidrro_el0,
            self.cpu.tpidr_el1,
            u64::from(self.cpu.contextidr),
            self.cpu.alternate_sp,
            self.cpu.mode as u64,
            u64::from(self.cpu.cntkctl),
            self.cpu.timers[0].compare,
            u64::from(self.cpu.timers[0].control),
            self.cpu.timers[1].compare,
            u64::from(self.cpu.timers[1].control),
            self.cpu.reservation.map_or(0, |r| r.address),
            self.cpu.reservation.map_or(0, |r| r.bytes as u64),
            u64::from(self.cpu.debug.monitor),
            u64::from(self.cpu.single_step),
        ] {
            put(&mut result, value);
        }
        for comparator in self.cpu.debug.breakpoints.iter().chain(&self.cpu.debug.watchpoints) {
            put(&mut result, comparator.value);
            put(&mut result, u64::from(comparator.control));
        }
        put(&mut result, u64::from(self.cpu.pan));
        put(&mut result, self.cpu.translation.par);
        for r in self.cpu.regs {
            put(&mut result, r);
        }
        for v in self.cpu.vectors {
            result.extend(v.to_le_bytes());
        }
        put(&mut result, self.input.len() as u64);
        result.extend(self.input.iter());
        put(&mut result, self.output.len() as u64);
        result.extend(&self.output);
        let block_state = self.block.snapshot();
        put(&mut result, block_state.len() as u64);
        result.extend(block_state);
        put(&mut result, self.cpu.idle_ticks);
        let gic_state = self.gic.encode();
        put(&mut result, gic_state.len() as u64);
        result.extend(gic_state);
        for value in self.uart.state() {
            put(&mut result, value);
        }
        let net_state = self.net.snapshot();
        put(&mut result, net_state.len() as u64);
        result.extend(net_state);
        if let Some(gpu) = &self.gpu {
            let state = gpu.snapshot();
            put(&mut result, state.len() as u64);
            result.extend(state);
        } else {
            put(&mut result, 0);
        }
        put(&mut result, self.cpu.fpcr);
        put(&mut result, self.cpu.fpsr);
        put(&mut result, u64::from(self.cpu.event));
        put(&mut result, self.cpu.wait_kind as u64);
        put(&mut result, u64::from(self.cpu.uao));
        if self.board_clock != BoardClockSource::LegacyOneMhz {
            put(&mut result, u64::from(self.board_clock as u8));
        }
        for (i, page) in self.ram.as_chunks::<PAGE>().0.iter().enumerate() {
            if page.iter().any(|b| *b != 0) {
                put(&mut result, i as u64);
                result.extend_from_slice(page);
            }
        }
        result
    }

    pub fn restore(source: &[u8]) -> Result<Self, Fault> {
        Self::decode_state(source, false)
    }

    pub(crate) fn decode_state(mut source: &[u8], clone: bool) -> Result<Self, Fault> {
        let magic = take(&mut source, LEGACY_MAGIC.len())?;
        if clone != (magic == b"TRGARM26") {
            return Err(Fault::Snapshot);
        }
        let version = match magic {
            b"TRGARM26" => 26,
            b"TRGARM05" => 5,
            b"TRGARM06" => 6,
            b"TRGARM07" => 7,
            b"TRGARM08" => 8,
            b"TRGARM09" => 9,
            b"TRGARM10" => 10,
            b"TRGARM11" => 11,
            b"TRGARM12" => 12,
            b"TRGARM13" => 13,
            b"TRGARM14" => 14,
            b"TRGARM15" => 15,
            b"TRGARM16" => 16,
            b"TRGARM17" => 17,
            b"TRGARM18" => 18,
            b"TRGARM19" => 19,
            b"TRGARM20" => 20,
            b"TRGARM21" => 21,
            b"TRGARM22" => 22,
            b"TRGARM23" => 23,
            magic if magic == LEGACY_MAGIC => 24,
            magic if magic == DARWIN_MAGIC => 25,
            _ => return Err(Fault::Snapshot),
        };
        let base = word(&mut source)?;
        let bytes = size(&mut source)?;
        if bytes == 0
            || bytes > 1024 * 1024 * 1024
            || bytes % (1024 * 1024) != 0
            || base.checked_add(bytes as u64).is_none()
        {
            return Err(Fault::Snapshot);
        }
        let mut cpu = Cpu {
            pc: word(&mut source)?,
            sp: word(&mut source)?,
            retired: word(&mut source)?,
            ..Default::default()
        };
        cpu.flags = u8::try_from(word(&mut source)?).map_err(|_| Fault::Snapshot)?;
        cpu.idle = match word(&mut source)? {
            0 => false,
            1 => true,
            _ => return Err(Fault::Snapshot),
        };
        cpu.daif = u8::try_from(word(&mut source)?).map_err(|_| Fault::Snapshot)?;
        cpu.sctlr = word(&mut source)?;
        cpu.cpacr = word(&mut source)?;
        cpu.vbar = word(&mut source)?;
        cpu.elr = word(&mut source)?;
        cpu.spsr = word(&mut source)?;
        cpu.esr = word(&mut source)?;
        cpu.far = word(&mut source)?;
        cpu.translation.ttbr = [word(&mut source)?, word(&mut source)?];
        cpu.translation.tcr = word(&mut source)?;
        cpu.translation.mair = word(&mut source)?;
        if version >= 6 {
            cpu.csselr = word(&mut source)?;
            if cpu.csselr > 15 {
                return Err(Fault::Snapshot);
            }
        }
        cpu.os_lock = if version >= 7 {
            match word(&mut source)? {
                0 => false,
                1 => true,
                _ => return Err(Fault::Snapshot),
            }
        } else {
            true
        };
        if version >= 8 {
            cpu.tpidr_el0 = word(&mut source)?;
            cpu.tpidrro_el0 = word(&mut source)?;
            cpu.tpidr_el1 = word(&mut source)?;
            cpu.contextidr = u32::try_from(word(&mut source)?).map_err(|_| Fault::Snapshot)?;
        }
        if version >= 9 {
            cpu.alternate_sp = word(&mut source)?;
            cpu.mode = match (version >= 14, word(&mut source)?) {
                (true, 0) => Mode::User,
                (true, 4) | (false, 1) => Mode::KernelThread,
                (true, 5) | (false, 0) => Mode::KernelHandler,
                _ => return Err(Fault::Snapshot),
            };
        }
        if version >= 10 {
            cpu.cntkctl = u16::try_from(word(&mut source)?).map_err(|_| Fault::Snapshot)?;
            if cpu.cntkctl > 0x3ff {
                return Err(Fault::Snapshot);
            }
            for timer in &mut cpu.timers {
                timer.compare = word(&mut source)?;
                timer.control = u8::try_from(word(&mut source)?).map_err(|_| Fault::Snapshot)?;
                if timer.control > 3 {
                    return Err(Fault::Snapshot);
                }
            }
        }
        if version >= 11 {
            let address = word(&mut source)?;
            let bytes = size(&mut source)?;
            cpu.reservation = match bytes {
                0 if address == 0 => None,
                1 | 2 | 4 | 8 | 16 if address & (bytes as u64 - 1) == 0 => {
                    Some(crate::exclusive::Reservation { address, bytes })
                }
                _ => return Err(Fault::Snapshot),
            };
        }
        if version >= 12 {
            cpu.debug.monitor = u32::try_from(word(&mut source)?).map_err(|_| Fault::Snapshot)?;
            cpu.single_step = match word(&mut source)? {
                0 => false,
                1 => true,
                _ => return Err(Fault::Snapshot),
            };
            for comparator in cpu.debug.breakpoints.iter_mut().chain(&mut cpu.debug.watchpoints) {
                comparator.value = word(&mut source)?;
                comparator.control = u32::try_from(word(&mut source)?).map_err(|_| Fault::Snapshot)?;
            }
        }
        if version >= 13 {
            cpu.pan = match word(&mut source)? {
                0 => false,
                1 => true,
                _ => return Err(Fault::Snapshot),
            };
        }
        if version >= 15 {
            cpu.translation.par = word(&mut source)?;
        }
        if cpu.flags > 15 || cpu.daif > 15 || cpu.sctlr & (1 << 25) != 0 || cpu.pc & 3 != 0 {
            return Err(Fault::Snapshot);
        }
        for r in &mut cpu.regs {
            *r = word(&mut source)?;
        }
        for v in &mut cpu.vectors {
            *v = u128::from_le_bytes(take(&mut source, 16)?.try_into().map_err(|_| Fault::Snapshot)?);
        }
        let n = size(&mut source)?;
        let input = take(&mut source, n)?.iter().copied().collect();
        let n = size(&mut source)?;
        let output = take(&mut source, n)?.to_vec();
        let block = if version >= 16 {
            let len = size(&mut source)?;
            let block = crate::virtio_block::BlockDevice::restore(take(&mut source, len)?)?;
            block.validate_ram(base, bytes)?;
            block
        } else {
            Default::default()
        };
        let gic = if version >= 17 {
            cpu.idle_ticks = word(&mut source)?;
            let len = size(&mut source)?;
            crate::gic::Gic::decode(take(&mut source, len)?)?
        } else {
            Default::default()
        };
        let uart = if version >= 18 {
            let mut fields = [0; 9];
            for value in &mut fields {
                *value = word(&mut source)?;
            }
            crate::uart::Uart::restore(fields)?
        } else {
            Default::default()
        };
        let net = if version >= 19 {
            let len = size(&mut source)?;
            let net = crate::virtio_net::NetDevice::restore(take(&mut source, len)?)?;
            net.validate_ram(base, bytes)?;
            net
        } else {
            Default::default()
        };
        let gpu = if version >= 20 {
            let len = size(&mut source)?;
            if len == 0 {
                None
            } else {
                Some(crate::virtio_gpu::GpuDevice::restore(
                    take(&mut source, len)?,
                    base,
                    bytes,
                )?)
            }
        } else {
            None
        };
        if version >= 21 {
            cpu.fpcr = word(&mut source)?;
            cpu.fpsr = word(&mut source)?;
            if cpu.fpcr & !Cpu::FPCR_MASK != 0 || cpu.fpsr & !Cpu::FPSR_MASK != 0 {
                return Err(Fault::Snapshot);
            }
        }
        if version >= 22 {
            cpu.event = match word(&mut source)? {
                0 => false,
                1 => true,
                _ => return Err(Fault::Snapshot),
            };
        }
        if version >= 23 {
            cpu.wait_kind = match word(&mut source)? {
                0 => WaitKind::Interrupt,
                1 if cpu.idle => WaitKind::Event,
                _ => return Err(Fault::Snapshot),
            };
        }
        if version >= 24 {
            cpu.uao = match word(&mut source)? {
                0 => false,
                1 => true,
                _ => return Err(Fault::Snapshot),
            };
        }
        let board_clock = if version >= 25 {
            BoardClockSource::from_snapshot(word(&mut source)?)?
        } else {
            BoardClockSource::LegacyOneMhz
        };
        let mut ram = vec![0; bytes];
        let mut prev = None;
        while !source.is_empty() {
            let index = size(&mut source)?;
            if index >= bytes / PAGE || prev.is_some_and(|last| index <= last) {
                return Err(Fault::Snapshot);
            }
            ram[index * PAGE..(index + 1) * PAGE].copy_from_slice(take(&mut source, PAGE)?);
            prev = Some(index);
        }
        Ok(Self {
            cpu,
            base,
            ram,
            instruction_memo: Default::default(),
            input,
            output,
            disk: None,
            block,
            gic,
            uart,
            net,
            gpu,
            board_clock,
            #[cfg(any(target_arch = "wasm32", test))]
            clone_gate: Default::default(),
        })
    }
}

#[cfg(test)]
mod tests;
