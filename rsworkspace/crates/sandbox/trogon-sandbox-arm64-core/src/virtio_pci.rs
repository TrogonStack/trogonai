use crate::{
    Fault,
    virtqueue::{MAX_QUEUE, Queue},
};
pub(crate) const ECAM: u64 = 0x40_1000_0000;
pub(crate) const ECAM_BYTES: u64 = 0x1000_0000;
pub(crate) const BAR_WINDOW: u64 = 0x1000_0000;
pub(crate) const BAR_WINDOW_BYTES: u64 = 0x2eff_0000;
const BAR_BYTES: u32 = 0x4000;

const NOTIFY: u64 = 0x1000;
const ISR: u64 = 0x2000;
const CONFIG: u64 = 0x3000;

pub(crate) fn field(bytes: &[u8], off: usize, size: usize) -> u64 {
    let mut data = [0; 8];
    if let Some(part) = bytes.get(off..off + size) {
        data[..size].copy_from_slice(part);
    }
    u64::from_le_bytes(data)
}

fn cap(buf: &mut [u8], at: usize, next: u8, kind: u8, offset: u32, len: u32) {
    let cap_size = if kind == 2 { 20 } else { 16 };
    buf[at..at + 4].copy_from_slice(&[9, next, cap_size, kind]);
    buf[at + 8..at + 12].copy_from_slice(&offset.to_le_bytes());
    buf[at + 12..at + 16].copy_from_slice(&len.to_le_bytes());
}

fn selected(value: u64, bank: u32) -> u32 {
    match bank {
        0 => value as u32,
        1 => (value >> 32) as u32,
        _ => 0,
    }
}

pub(crate) fn take<const N: usize>(src: &mut &[u8]) -> Result<[u8; N], Fault> {
    let (head, tail) = src.split_at_checked(N).ok_or(Fault::Snapshot)?;
    *src = tail;
    head.try_into().map_err(|_| Fault::Snapshot)
}

impl<const N: usize> Transport<N> {
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        out.extend(self.pci_command.to_le_bytes());
        out.extend(self.bar.to_le_bytes());
        out.extend(self.features_select.to_le_bytes());
        out.extend(self.driver_select.to_le_bytes());
        out.extend(self.driver_features.to_le_bytes());
        out.extend(self.queue_select.to_le_bytes());
        for (i, q) in self.queues.iter().enumerate() {
            out.extend(q.size.to_le_bytes());
            out.push(q.enabled.into());
            if i == 0 {
                out.extend([self.status, self.isr]);
            }
            for a in q.addresses {
                out.extend(a.to_le_bytes());
            }
            out.extend(q.consumed.to_le_bytes());
            out.extend(q.used.to_le_bytes());
        }
    }
    pub(crate) fn decode(src: &mut &[u8], profile: &Profile) -> Result<Self, Fault> {
        let pci_command = u16::from_le_bytes(take(src)?);
        let bar = u32::from_le_bytes(take(src)?);
        let features_select = u32::from_le_bytes(take(src)?);
        let driver_select = u32::from_le_bytes(take(src)?);
        let driver_features = u64::from_le_bytes(take(src)?);
        let queue_select = u16::from_le_bytes(take(src)?);
        if pci_command & !0x406 != 0 || !bar.is_multiple_of(BAR_BYTES) {
            return Err(Fault::Snapshot);
        }
        let mut state = Self {
            pci_command,
            bar,
            features_select,
            driver_select,
            driver_features,
            queue_select,
            ..Default::default()
        };
        for (i, q) in state.queues.iter_mut().enumerate() {
            q.size = u16::from_le_bytes(take(src)?);
            let [enabled] = take(src)?;
            if !q.size.is_power_of_two() || q.size > MAX_QUEUE || enabled > 1 {
                return Err(Fault::Snapshot);
            }
            q.enabled = enabled != 0;
            if i == 0 {
                [state.status, state.isr] = take(src)?;
            }
            for a in &mut q.addresses {
                *a = u64::from_le_bytes(take(src)?);
            }
            q.consumed = u16::from_le_bytes(take(src)?);
            q.used = u16::from_le_bytes(take(src)?);
        }
        if state.isr > 3
            || (state.status & FEATURES_OK != 0
                && (state.driver_features & !profile.features != 0 || state.driver_features & (1 << 32) == 0))
        {
            return Err(Fault::Snapshot);
        }
        Ok(state)
    }
    pub(crate) fn validate_ram(&self, base: u64, len: usize) -> Result<(), Fault> {
        if self.queues.iter().any(|q| q.enabled && !q.valid(base, len)) {
            return Err(Fault::Snapshot);
        }
        Ok(())
    }
}

pub(crate) const BLOCK_FUNCTION: u64 = 1 << 15;
pub(crate) const NET_FUNCTION: u64 = 2 << 15;
pub(crate) const GPU_FUNCTION: u64 = 3 << 15;
const FEATURES_OK: u8 = 8;
const DRIVER_OK: u8 = 4;
const NEEDS_RESET: u8 = 64;

pub(crate) struct Profile {
    function: u64,
    device: u16,
    class: u8,
    config_size: u32,
    pub features: u64,
}
pub(crate) const BLOCK: Profile = Profile {
    function: BLOCK_FUNCTION,
    device: 2,
    class: 1,
    config_size: 24,
    features: (1 << 32) | (1 << 9) | (1 << 6) | (1 << 2) | (1 << 1),
};
pub(crate) const NET: Profile = Profile {
    function: NET_FUNCTION,
    device: 1,
    class: 2,
    config_size: 12,
    features: (1 << 32) | (1 << 16) | (1 << 5) | (1 << 3),
};
pub(crate) const GPU: Profile = Profile {
    function: GPU_FUNCTION,
    device: 0x50,
    class: 3,
    config_size: 64,
    features: 1 << 32,
};
pub(crate) struct Transport<const N: usize> {
    pub pci_command: u16,
    pub bar: u32,
    pub features_select: u32,
    pub driver_select: u32,
    pub driver_features: u64,
    pub queue_select: u16,
    pub queues: [Queue; N],
    pub status: u8,
    pub isr: u8,
}
impl<const N: usize> Default for Transport<N> {
    fn default() -> Self {
        Self {
            pci_command: 0,
            bar: 0,
            features_select: 0,
            driver_select: 0,
            driver_features: 0,
            queue_select: 0,
            queues: std::array::from_fn(|_| Queue::default()),
            status: 0,
            isr: 0,
        }
    }
}
impl<const N: usize> Transport<N> {
    pub(crate) fn usable(&self, index: usize) -> bool {
        self.pci_command & 4 != 0
            && self.status & (DRIVER_OK | NEEDS_RESET | 128) == DRIVER_OK
            && self.queues.get(index).is_some_and(|q| q.enabled)
    }
    pub(crate) fn needs_reset(&mut self) {
        self.status |= NEEDS_RESET;
        self.isr |= 2;
    }
    pub(crate) fn irq_asserted(&self) -> bool {
        self.isr != 0 && self.pci_command & (1 << 10) == 0
    }

    fn set_status(&mut self, value: u8, features: u64) {
        if value == 0 {
            self.features_select = 0;
            self.driver_select = 0;
            self.driver_features = 0;
            self.queue_select = 0;
            self.queues = std::array::from_fn(|_| Queue::default());
            self.status = 0;
            self.isr = 0;
            return;
        }
        if value & self.status != self.status {
            return;
        }
        self.status = value;
        if self.driver_features & !features != 0 || self.driver_features & (1 << 32) == 0 {
            self.status &= !(FEATURES_OK | DRIVER_OK);
        }
        if self.status & (1 | 2 | FEATURES_OK) != (1 | 2 | FEATURES_OK) {
            self.status &= !DRIVER_OK;
        }
    }

    pub(crate) fn pci_read(&self, profile: &Profile, offset: u64, size: usize) -> u64 {
        let function = offset & !4095;
        if function != profile.function && function != 0 {
            return field(&[255; 8], 0, size);
        }
        let reg = (offset & 4095) as usize;
        let mut config = [0; 256];
        if function == 0 {
            config[0..4].copy_from_slice(&[0x36, 0x1b, 0x08, 0x00]);
            config[0x0b] = 6;
        } else {
            config[0..2].copy_from_slice(&0x1af4u16.to_le_bytes());
            config[2..4].copy_from_slice(&(0x1040 + profile.device).to_le_bytes());
            config[4..6].copy_from_slice(&self.pci_command.to_le_bytes());
            config[6] = 0x10 | (u8::from(self.irq_asserted()) << 3);
            config[8] = 1;
            config[0x0b] = profile.class;
            config[0x10..0x14].copy_from_slice(&self.bar.to_le_bytes());
            config[0x2c..0x2e].copy_from_slice(&0x1af4u16.to_le_bytes());
            config[0x2e..0x30].copy_from_slice(&profile.device.to_le_bytes());
            config[0x34] = 0x40;
            config[0x3c] = 0xff;
            config[0x3d] = 1;
            cap(&mut config, 0x40, 0x50, 1, 0, 56);
            cap(&mut config, 0x50, 0x64, 2, NOTIFY as u32, (N as u32 - 1) * 4 + 2);
            config[0x60..0x64].copy_from_slice(&4u32.to_le_bytes());
            cap(&mut config, 0x64, 0x74, 3, ISR as u32, 1);
            cap(&mut config, 0x74, 0, 4, CONFIG as u32, profile.config_size);
        }
        field(&config, reg, size)
    }

    pub(crate) fn pci_write(&mut self, profile: &Profile, offset: u64, size: usize, value: u64) {
        if offset & !4095 != profile.function {
            return;
        }
        let reg = (offset & 4095) as usize;
        let mut cmd = self.pci_command.to_le_bytes();
        let mut bar = self.bar.to_le_bytes();
        for (i, byte) in value.to_le_bytes().into_iter().enumerate().take(size) {
            match reg + i {
                a @ 4..=5 => cmd[a - 4] = byte,
                a @ 0x10..=0x13 => bar[a - 0x10] = byte,
                _ => {}
            }
        }
        self.pci_command = u16::from_le_bytes(cmd) & 0x406;
        self.bar = u32::from_le_bytes(bar) & !(BAR_BYTES - 1);
    }

    pub(crate) fn bar_offset(&self, addr: u64, size: usize) -> Option<u64> {
        let base = u64::from(self.bar);
        if self.pci_command & 2 == 0 || base < BAR_WINDOW || base + u64::from(BAR_BYTES) > BAR_WINDOW + BAR_WINDOW_BYTES
        {
            return None;
        }
        let off = addr.checked_sub(base)?;
        (off.checked_add(size as u64)? <= u64::from(BAR_BYTES)).then_some(off)
    }

    pub(crate) fn bar_read(&mut self, off: u64, size: usize, features: u64, config: &[u8]) -> u64 {
        if off == ISR && size == 1 {
            return std::mem::take(&mut self.isr).into();
        }
        if off >= CONFIG {
            return field(config, (off - CONFIG) as usize, size);
        }
        let mut common = [0; 56];
        common[..4].copy_from_slice(&self.features_select.to_le_bytes());
        common[4..8].copy_from_slice(&selected(features, self.features_select).to_le_bytes());
        common[8..12].copy_from_slice(&self.driver_select.to_le_bytes());
        common[12..16].copy_from_slice(&selected(self.driver_features, self.driver_select).to_le_bytes());
        common[16..18].copy_from_slice(&u16::MAX.to_le_bytes());
        common[18..20].copy_from_slice(&(N as u16).to_le_bytes());
        common[20] = self.status;
        common[22..24].copy_from_slice(&self.queue_select.to_le_bytes());
        if let Some(queue) = self.queues.get(self.queue_select as usize) {
            common[30..32].copy_from_slice(&self.queue_select.to_le_bytes());
            common[24..26].copy_from_slice(&queue.size.to_le_bytes());
            common[26..28].copy_from_slice(&u16::MAX.to_le_bytes());
            common[28..30].copy_from_slice(&u16::from(queue.enabled).to_le_bytes());
            for (i, addr) in queue.addresses.iter().enumerate() {
                common[32 + i * 8..40 + i * 8].copy_from_slice(&addr.to_le_bytes());
            }
        }
        field(&common, off as usize, size)
    }

    pub(crate) fn bar_write(
        &mut self,
        off: u64,
        size: usize,
        value: u64,
        features: u64,
        ram_base: u64,
        ram_len: usize,
    ) -> Option<usize> {
        if let Some(offset) = off.checked_sub(NOTIFY)
            && offset < (N as u64) * 4
            && offset % 4 == 0
            && matches!(size, 2 | 4)
            && value == offset / 4
        {
            return Some(value as usize);
        }
        match (off, size) {
            (0, 4) => self.features_select = value as u32,
            (8, 4) => self.driver_select = value as u32,
            (12, 4) if self.status & FEATURES_OK == 0 && self.driver_select < 2 => {
                let shift = self.driver_select * 32;
                self.driver_features =
                    (self.driver_features & !(u64::from(u32::MAX) << shift)) | (u64::from(value as u32) << shift);
            }
            (20, 1) => self.set_status(value as u8, features),
            (22, 2) => self.queue_select = value as u16,

            _ if self.queues.get(self.queue_select as usize).is_none_or(|q| q.enabled) => {}
            (24, 2) if value != 0 && value <= u64::from(MAX_QUEUE) && value.is_power_of_two() => {
                self.queues[self.queue_select as usize].size = value as u16
            }
            (28, 2) if value == 1 && self.status & FEATURES_OK != 0 => {
                self.queues[self.queue_select as usize].enabled =
                    self.queues[self.queue_select as usize].valid(ram_base, ram_len);
            }
            (32..=55, 4 | 8) if (off as usize).is_multiple_of(size) => {
                let idx = ((off - 32) / 8) as usize;
                let mut bytes = self.queues[self.queue_select as usize].addresses[idx].to_le_bytes();
                let half = (off & 7) as usize;
                bytes[half..half + size].copy_from_slice(&value.to_le_bytes()[..size]);
                self.queues[self.queue_select as usize].addresses[idx] = u64::from_le_bytes(bytes);
            }
            _ => {}
        }
        None
    }
}
