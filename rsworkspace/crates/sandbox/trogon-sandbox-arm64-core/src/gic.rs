//! Single-PE GICv3 with affinity routing, one security state and five priority bits.

mod constants;

use constants::{AFFINITY, INTERRUPTS, PRIORITY_MASK, ROUTE_ANY, SGI_FRAME, SPURIOUS};
pub(crate) use constants::{DISTRIBUTOR, REDISTRIBUTOR};

use crate::Fault;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Interrupt {
    group1: bool,
    enabled: bool,
    pending: bool,
    active: bool,
    edge: bool,
    level: bool,
    priority: u8,
    route: u64,
}

impl Interrupt {
    fn is_pending(self) -> bool {
        self.pending || (!self.edge && self.level)
    }

    fn flags(self) -> u8 {
        u8::from(self.group1)
            | (u8::from(self.enabled) << 1)
            | (u8::from(self.pending) << 2)
            | (u8::from(self.active) << 3)
            | (u8::from(self.edge) << 4)
            | (u8::from(self.level) << 5)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Gic {
    inputs: [Interrupt; INTERRUPTS],
    distributor: u8,
    cpu: u8,
    sleeping: bool,
    pmr: u8,
    bpr: [u8; 2],
    ctlr: u8,
    active_priorities: [u32; 2],
    next: [u32; 2],
}

impl Default for Gic {
    fn default() -> Self {
        let mut inputs = [Interrupt::default(); INTERRUPTS];
        for irq in &mut inputs[..16] {
            irq.edge = true;
        }
        Self {
            inputs,
            distributor: 0,
            cpu: 0,
            sleeping: true,
            pmr: 0,
            bpr: [2; 2],
            ctlr: 0,
            active_priorities: [0; 2],
            next: [SPURIOUS; 2],
        }
    }
}

impl Gic {
    pub(crate) fn contains(addr: u64) -> bool {
        (DISTRIBUTOR..DISTRIBUTOR + 0x1_0000).contains(&addr)
            || (REDISTRIBUTOR..REDISTRIBUTOR + 0x2_0000).contains(&addr)
    }

    pub(crate) fn irq_pending(&self) -> bool {
        self.signaled(1) != SPURIOUS
    }
    pub(crate) fn fiq_pending(&self) -> bool {
        self.signaled(0) != SPURIOUS
    }

    pub(crate) fn set_level(&mut self, intid: u32, high: bool) {
        let Some(irq) = self.inputs.get_mut(intid as usize) else {
            return;
        };
        if irq.level == high {
            return;
        }
        irq.level = high;
        if irq.edge && high {
            irq.pending = true;
        }
        self.refresh();
    }

    fn running_priority(&self) -> u8 {
        let active = self.active_priorities[0] | self.active_priorities[1];
        if active == 0 {
            0xff
        } else {
            (active.trailing_zeros() * 8) as u8
        }
    }

    fn separate_group_one_binary_point(&self) -> u8 {
        // Older snapshots encode two without changing the effective preemption boundary.
        self.bpr[1].max(3)
    }

    fn group_priority(&self, irq: Interrupt) -> u8 {
        let subpriority_bits = if irq.group1 && self.ctlr & 1 == 0 {
            self.separate_group_one_binary_point()
        } else {
            self.bpr[0] + 1
        };
        irq.priority & (u16::from(u8::MAX) << subpriority_bits) as u8
    }

    fn signaled(&self, group: usize) -> u32 {
        let id = self.next[group];
        if id != SPURIOUS {
            let irq = self.inputs[id as usize];
            if irq.priority < self.pmr && self.group_priority(irq) < self.running_priority() {
                return id;
            }
        }
        SPURIOUS
    }

    fn refresh(&mut self) {
        self.next = [SPURIOUS; 2];
        let enabled = self.distributor & self.cpu;
        if self.sleeping || enabled == 0 {
            return;
        }
        for (id, &irq) in self.inputs.iter().enumerate() {
            let group = usize::from(irq.group1);
            if !irq.enabled
                || irq.active
                || !irq.is_pending()
                || enabled & (1 << group) == 0
                || (id >= 32 && irq.route & ROUTE_ANY == 0 && irq.route & AFFINITY != 0)
            {
                continue;
            }
            let best = self.next[group];
            if best == SPURIOUS || irq.priority < self.inputs[best as usize].priority {
                self.next[group] = id as u32;
            }
        }
    }

    fn acknowledge(&mut self, group: usize) -> u32 {
        let id = self.signaled(group);
        if id != SPURIOUS {
            let priority = self.group_priority(self.inputs[id as usize]);
            let irq = &mut self.inputs[id as usize];
            irq.pending = false;
            irq.active = true;
            self.active_priorities[group] |= 1 << (priority >> 3);
            self.refresh();
        }
        id
    }

    fn end_interrupt(&mut self, group: usize, id: u32) {
        let Some(irq) = self.inputs.get(id as usize) else {
            return;
        };
        // Split deactivation can precede the CPU-interface priority drop.
        if usize::from(irq.group1) != group || (self.ctlr & 2 == 0 && !irq.active) {
            return;
        }
        let priorities = &mut self.active_priorities[group];
        *priorities &= priorities.wrapping_sub(1);
        if self.ctlr & 2 == 0 {
            self.inputs[id as usize].active = false;
        }
    }

    // An SGI written with IRM targets every PE except the issuing PE. This machine has one PE.
    fn send_sgi(&mut self, group1: bool, value: u64) {
        let others = (1 << 40) | (0xff << 48) | (0xf << 44) | (0xff << 32) | (0xff << 16);
        if value & others != 0 || value & 1 == 0 {
            return;
        }
        let irq = &mut self.inputs[((value >> 24) & 15) as usize];
        if irq.group1 == group1 {
            irq.pending = true;
        }
    }

    pub(crate) fn read_sys(&mut self, instruction: u32) -> Option<u64> {
        let value = match instruction & !31 {
            0xd5384600 => self.pmr.into(), // ICC_PMR_EL1
            0xd538c800 => self.acknowledge(0),
            0xd538c840 => self.next[0],
            0xd538c860 => self.bpr[0].into(),
            0xd538c880 => self.active_priorities[0],
            0xd538c900 => self.active_priorities[1],
            0xd538cb60 => self.running_priority().into(),
            0xd538cc00 => self.acknowledge(1),
            0xd538cc40 => self.next[1],
            0xd538cc60 => u32::from(if self.ctlr & 1 == 0 {
                self.separate_group_one_binary_point()
            } else {
                (self.bpr[0] + 1).min(7)
            }),
            0xd538cc80 => (4 << 8) | u32::from(self.ctlr), // ICC_CTLR_EL1, PRIbits=5
            0xd538cca0 => 7,                               // ICC_SRE_EL1
            0xd538ccc0 => u32::from(self.cpu & 1),
            0xd538cce0 => u32::from(self.cpu >> 1),
            _ => return None,
        };
        Some(u64::from(value))
    }

    pub(crate) fn write_sys(&mut self, instruction: u32, value: u64) -> bool {
        match instruction & !31 {
            0xd5184600 => self.pmr = value as u8 & PRIORITY_MASK,
            0xd518c820 => self.end_interrupt(0, (value & 0xff_ffff) as u32),
            0xd518c860 => self.bpr[0] = ((value & 7) as u8).max(2),
            0xd518c880 => self.active_priorities[0] = value as u32,
            0xd518c900 => self.active_priorities[1] = value as u32,
            0xd518cb20 => {
                // ICC_DIR_EL1
                if self.ctlr & 2 != 0
                    && let Some(irq) = self.inputs.get_mut((value & 0xff_ffff) as usize)
                {
                    irq.active = false;
                }
            }
            0xd518cba0 => self.send_sgi(true, value),
            0xd518cbc0 | 0xd518cbe0 => self.send_sgi(false, value),
            0xd518cc20 => self.end_interrupt(1, (value & 0xff_ffff) as u32),
            0xd518cc60 => {
                if self.ctlr & 1 == 0 {
                    self.bpr[1] = ((value & 7) as u8).max(3);
                }
            }
            0xd518cc80 => self.ctlr = value as u8 & 3,
            0xd518cca0 => {}
            0xd518ccc0 => self.cpu = (self.cpu & !1) | (value as u8 & 1),
            0xd518cce0 => self.cpu = (self.cpu & !2) | ((value as u8 & 1) << 1),
            _ => return false,
        }
        self.refresh();
        true
    }
}

#[derive(Clone, Copy)]
enum Bank {
    Group,
    EnableSet,
    EnableClear,
    PendingSet,
    PendingClear,
    ActiveSet,
    ActiveClear,
}
impl Bank {
    fn at(offset: usize) -> Option<(Self, usize)> {
        let bank = match offset & !0x7f {
            0x80 => Self::Group,
            0x100 => Self::EnableSet,
            0x180 => Self::EnableClear,
            0x200 => Self::PendingSet,
            0x280 => Self::PendingClear,
            0x300 => Self::ActiveSet,
            0x380 => Self::ActiveClear,
            _ => return None,
        };
        Some((bank, (offset & 0x7c) * 8))
    }

    fn read(self, irq: Interrupt) -> bool {
        match self {
            Self::Group => irq.group1,
            Self::EnableSet | Self::EnableClear => irq.enabled,
            Self::PendingSet | Self::PendingClear => irq.is_pending(),
            Self::ActiveSet | Self::ActiveClear => irq.active,
        }
    }

    fn write(self, irq: &mut Interrupt, one: bool) {
        match self {
            Self::Group => irq.group1 = one,
            Self::EnableSet if one => irq.enabled = true,
            Self::EnableClear if one => irq.enabled = false,
            Self::PendingSet if one => irq.pending = true,
            Self::PendingClear if one => irq.pending = false,
            Self::ActiveSet if one => irq.active = true,
            Self::ActiveClear if one => irq.active = false,
            _ => {}
        }
    }
}

impl Gic {
    fn frame(addr: u64, size: usize) -> Result<(u64, usize), Fault> {
        if !Self::contains(addr) || !matches!(size, 1 | 2 | 4 | 8) || !addr.is_multiple_of(size as u64) {
            return Err(Fault::Address(addr));
        }
        let base = if addr < REDISTRIBUTOR {
            DISTRIBUTOR
        } else if addr < SGI_FRAME {
            REDISTRIBUTOR
        } else {
            SGI_FRAME
        };
        Ok((base, (addr - base) as usize))
    }

    fn owns(frame: u64, id: usize) -> bool {
        (frame == SGI_FRAME && id < 32) || (frame == DISTRIBUTOR && (32..INTERRUPTS).contains(&id))
    }

    pub(crate) fn read_mmio(&self, addr: u64, size: usize) -> Result<u64, Fault> {
        let (frame, offset) = Self::frame(addr, size)?;
        if size == 8 {
            return Ok(self.read_mmio(addr, 4)? | (self.read_mmio(addr + 4, 4)? << 32));
        }
        if frame != REDISTRIBUTOR && (0x400..0x800).contains(&offset) {
            let mut value = 0;
            for byte in 0..size {
                let id = offset - 0x400 + byte;
                if Self::owns(frame, id) {
                    value |= u64::from(self.inputs[id].priority) << (8 * byte);
                }
            }
            return Ok(value);
        }
        if size != 4 {
            return Ok(0);
        }
        if frame != REDISTRIBUTOR {
            if let Some((bank, first)) = Bank::at(offset) {
                let mut value = 0;
                for bit in 0..32 {
                    let id = first + bit;
                    if Self::owns(frame, id) && bank.read(self.inputs[id]) {
                        value |= 1 << bit;
                    }
                }
                return Ok(value);
            }
            if (0xc00..0xd00).contains(&offset) {
                let first = (offset - 0xc00) * 4;
                let mut value = 0;
                for bit in 0..16 {
                    let id = first + bit;
                    if Self::owns(frame, id) && self.inputs[id].edge {
                        value |= 2 << (2 * bit);
                    }
                }
                return Ok(value);
            }
        }
        if frame == DISTRIBUTOR && (0x6100..0x6000 + INTERRUPTS * 8).contains(&offset) {
            let id = (offset - 0x6000) / 8;
            return Ok((self.inputs[id].route >> ((offset & 4) * 8)) & u64::from(u32::MAX));
        }
        Ok(match (frame, offset) {
            (DISTRIBUTOR, 0) => 0x50 | u64::from(self.distributor),
            (DISTRIBUTOR, 4) => (INTERRUPTS / 32 - 1) as u64,
            (REDISTRIBUTOR, 8) => 1 << 4, // Last redistributor
            (REDISTRIBUTOR, 0x14) => {
                if self.sleeping {
                    6
                } else {
                    0
                }
            }
            (DISTRIBUTOR | REDISTRIBUTOR, 0xffe8) => 0x30, // Peripheral ID2, GICv3
            _ => 0,
        })
    }

    pub(crate) fn write_mmio(&mut self, addr: u64, size: usize, value: u64) -> Result<(), Fault> {
        let (frame, offset) = Self::frame(addr, size)?;
        if size == 8 {
            self.write_mmio(addr, 4, value & u64::from(u32::MAX))?;
            return self.write_mmio(addr + 4, 4, value >> 32);
        }
        if frame != REDISTRIBUTOR && (0x400..0x800).contains(&offset) {
            for byte in 0..size {
                let id = offset - 0x400 + byte;
                if Self::owns(frame, id) {
                    self.inputs[id].priority = (value >> (8 * byte)) as u8 & PRIORITY_MASK;
                }
            }
        } else if size == 4 {
            if frame != REDISTRIBUTOR
                && let Some((bank, first)) = Bank::at(offset)
            {
                for bit in 0..32 {
                    let id = first + bit;
                    if Self::owns(frame, id) {
                        bank.write(&mut self.inputs[id], (value >> bit) & 1 != 0);
                    }
                }
            } else if frame != REDISTRIBUTOR && (0xc00..0xd00).contains(&offset) {
                let first = (offset - 0xc00) * 4;
                for bit in 0..16 {
                    let id = first + bit;
                    if id >= 16 && Self::owns(frame, id) {
                        self.inputs[id].edge = (value >> (2 * bit)) & 2 != 0;
                    }
                }
            } else if frame == DISTRIBUTOR && (0x6100..0x6000 + INTERRUPTS * 8).contains(&offset) {
                let irq = &mut self.inputs[(offset - 0x6000) / 8];
                let shift = (offset & 4) * 8;
                let mask = u64::from(u32::MAX) << shift;
                irq.route = (irq.route & !mask) | ((value << shift) & mask & (AFFINITY | ROUTE_ANY));
            } else if (frame, offset) == (DISTRIBUTOR, 0) {
                self.distributor = value as u8 & 3;
            } else if (frame, offset) == (REDISTRIBUTOR, 0x14) {
                self.sleeping = value & 2 != 0;
            }
        }
        self.refresh();
        Ok(())
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(19 + 10 * INTERRUPTS);
        out.extend(b"GIC1");
        out.extend([
            self.distributor,
            self.cpu,
            u8::from(self.sleeping),
            self.pmr,
            self.bpr[0],
            self.bpr[1],
            self.ctlr,
        ]);
        for active in self.active_priorities {
            out.extend(active.to_le_bytes());
        }
        for irq in self.inputs {
            out.extend([irq.flags(), irq.priority]);
            out.extend(irq.route.to_le_bytes());
        }
        out
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, Fault> {
        if bytes.len() != 19 + 10 * INTERRUPTS
            || &bytes[..4] != b"GIC1"
            || bytes[4] > 3
            || bytes[5] > 3
            || bytes[6] > 1
            || bytes[7] & !PRIORITY_MASK != 0
            || !(2..=7).contains(&bytes[8])
            || !(2..=7).contains(&bytes[9])
            || bytes[10] > 3
        {
            return Err(Fault::Snapshot);
        }
        let mut gic = Self {
            distributor: bytes[4],
            cpu: bytes[5],
            sleeping: bytes[6] != 0,
            pmr: bytes[7],
            bpr: [bytes[8], bytes[9]],
            ctlr: bytes[10],
            active_priorities: [
                u32::from_le_bytes(bytes[11..15].try_into().map_err(|_| Fault::Snapshot)?),
                u32::from_le_bytes(bytes[15..19].try_into().map_err(|_| Fault::Snapshot)?),
            ],
            ..Self::default()
        };
        for (id, chunk) in bytes[19..].as_chunks::<10>().0.iter().enumerate() {
            let flags = chunk[0];
            let route = u64::from_le_bytes(chunk[2..10].try_into().map_err(|_| Fault::Snapshot)?);
            if flags & !0x3f != 0
                || chunk[1] & !PRIORITY_MASK != 0
                || route & !(AFFINITY | ROUTE_ANY) != 0
                || (id < 32 && route != 0)
                || (id < 16 && flags & 16 == 0)
            {
                return Err(Fault::Snapshot);
            }
            gic.inputs[id] = Interrupt {
                group1: flags & 1 != 0,
                enabled: flags & 2 != 0,
                pending: flags & 4 != 0,
                active: flags & 8 != 0,
                edge: flags & 16 != 0,
                level: flags & 32 != 0,
                priority: chunk[1],
                route,
            };
        }
        gic.refresh();
        Ok(gic)
    }
}

#[cfg(test)]
mod tests;
