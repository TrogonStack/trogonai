use crate::{
    Fault, Machine,
    virtio_pci::{NET, Transport, take},
    virtqueue::{Descriptor, length},
};

const RX: usize = 0;
const TX: usize = 1;
const HEADER: usize = 12;
const MAX_FRAME: usize = 1518;
const MAC: [u8; 6] = [0x02, 0xdc, 0x72, 0, 0, 1];

#[derive(Default)]
pub(crate) struct NetDevice {
    pci: Transport<2>,
    link_up: bool,
    generation: u8,
    pub(crate) names: Vec<String>,
}

impl NetDevice {
    pub(crate) fn pci_read(&self, off: u64, size: usize) -> u64 {
        self.pci.pci_read(&NET, off, size)
    }
    pub(crate) fn pci_write(&mut self, off: u64, size: usize, value: u64) {
        self.pci.pci_write(&NET, off, size, value);
    }
    pub(crate) fn bar_offset(&self, addr: u64, size: usize) -> Option<u64> {
        self.pci.bar_offset(addr, size)
    }
    pub(crate) fn bar_read(&mut self, off: u64, size: usize) -> u64 {
        if off == 21 && size == 1 {
            return self.generation.into();
        }
        let mut config = [0; 12];
        config[..6].copy_from_slice(&MAC);
        config[6..8].copy_from_slice(&u16::from(self.link_up).to_le_bytes());
        config[10..12].copy_from_slice(&1500u16.to_le_bytes());
        self.pci.bar_read(off, size, NET.features, &config)
    }
    pub(crate) fn bar_write(&mut self, off: u64, size: usize, value: u64, base: u64, ram_len: usize) {
        self.pci.bar_write(off, size, value, NET.features, base, ram_len);
    }
    pub(crate) fn irq_asserted(&self) -> bool {
        self.pci.irq_asserted()
    }

    fn set_link(&mut self, up: bool) {
        if self.link_up != up {
            self.link_up = up;
            self.generation = self.generation.wrapping_add(1);
            if self.pci.status & 4 != 0 {
                self.pci.isr |= 2;
            }
        }
    }

    fn transmit(&mut self, base: u64, ram: &mut [u8]) -> Result<Option<Vec<u8>>, Fault> {
        if !self.link_up || !self.pci.usable(TX) {
            return Ok(None);
        }
        let q = &mut self.pci.queues[TX];
        let Some(chain) = q.front(base, ram)? else {
            return Ok(None);
        };
        if chain.buffers.iter().any(|d| d.writable) {
            return Err(Fault::Device);
        }
        let len = length(&chain.buffers, HEADER + MAX_FRAME)?;
        if len < HEADER + 14 {
            return Err(Fault::Device);
        }
        let mut bytes = Vec::with_capacity(len);
        for d in &chain.buffers {
            bytes.extend_from_slice(&ram[d.buffer.clone()]);
        }
        if bytes[0] != 0 || bytes[1] != 0 {
            return Err(Fault::Device);
        }
        let frame = bytes.split_off(HEADER);
        self.pci.isr |= u8::from(q.complete(ram, chain, 0));
        Ok(Some(frame))
    }

    fn receive(&mut self, frame: &[u8], base: u64, ram: &mut [u8]) -> Result<bool, Fault> {
        if !self.link_up || !self.pci.usable(RX) {
            return Ok(false);
        }
        let q = &mut self.pci.queues[RX];
        let count = q.pending(base, ram)?;
        for _ in 0..count {
            let chain = q.front(base, ram)?.ok_or(Fault::Device)?;
            if chain.buffers.iter().any(|d| !d.writable) {
                return Err(Fault::Device);
            }
            let capacity = chain
                .buffers
                .iter()
                .fold(0usize, |total, d| total.saturating_add(d.buffer.len()));
            let needed = HEADER + frame.len();
            if capacity < needed {
                self.pci.isr |= u8::from(q.complete(ram, chain, 0));
                continue;
            }
            let mut packet = Vec::with_capacity(needed);
            packet.resize(HEADER, 0);
            packet[10] = 1;
            packet.extend_from_slice(frame);
            scatter(ram, &chain.buffers, &packet);
            self.pci.isr |= u8::from(q.complete(ram, chain, needed as u32));
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn snapshot(&self) -> Vec<u8> {
        let mut out = b"NET1".to_vec();
        self.pci.encode(&mut out);
        out.extend([self.link_up.into(), self.generation]);
        out.extend_from_slice(&(self.names.len() as u32).to_le_bytes());
        for name in &self.names {
            out.extend_from_slice(&(name.len() as u32).to_le_bytes());
            out.extend_from_slice(name.as_bytes());
        }
        out
    }
    pub(crate) fn restore(mut src: &[u8]) -> Result<Self, Fault> {
        if &take::<4>(&mut src)? != b"NET1" {
            return Err(Fault::Snapshot);
        }
        let pci = Transport::decode(&mut src, &NET)?;
        let [up, generation] = take(&mut src)?;
        let count = u32::from_le_bytes(take(&mut src)?);
        if up > 1 || count > 254 {
            return Err(Fault::Snapshot);
        }
        let mut names = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let len = u32::from_le_bytes(take(&mut src)?) as usize;
            if !(1..=253).contains(&len) {
                return Err(Fault::Snapshot);
            }
            let (bytes, rest) = src.split_at_checked(len).ok_or(Fault::Snapshot)?;
            let name = std::str::from_utf8(bytes).map_err(|_| Fault::Snapshot)?;
            if !valid_hostname(name) || names.iter().any(|other: &String| other.eq_ignore_ascii_case(name)) {
                return Err(Fault::Snapshot);
            }
            names.push(name.to_owned());
            src = rest;
        }
        if !src.is_empty() {
            return Err(Fault::Snapshot);
        }
        Ok(Self {
            pci,
            link_up: up != 0,
            generation,
            names,
        })
    }
    pub(crate) fn validate_ram(&self, base: u64, len: usize) -> Result<(), Fault> {
        self.pci.validate_ram(base, len)
    }
}

pub(crate) fn valid_hostname(name: &str) -> bool {
    (1..=253).contains(&name.len())
        && name.split('.').all(|label| {
            let bytes = label.as_bytes();
            (1..=63).contains(&bytes.len())
                && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
                && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
                && bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        })
}

fn scatter(ram: &mut [u8], buffers: &[Descriptor], mut data: &[u8]) {
    for d in buffers {
        let n = data.len().min(d.buffer.len());
        ram[d.buffer.start..d.buffer.start + n].copy_from_slice(&data[..n]);
        data = &data[n..];
        if data.is_empty() {
            break;
        }
    }
}

impl Machine {
    pub fn set_network_link(&mut self, up: bool) {
        self.net.set_link(up);
    }
    pub fn network_tx_pending(&self) -> bool {
        self.net.pci.usable(TX)
            && self.net.pci.queues[TX]
                .pending(self.base, &self.ram)
                .is_ok_and(|n| n != 0)
    }
    pub fn take_tx_frame(&mut self) -> Option<Vec<u8>> {
        match self.net.transmit(self.base, &mut self.ram) {
            Ok(frame) => frame,
            Err(_) => {
                self.net.pci.needs_reset();
                None
            }
        }
    }
    pub fn receive_frame(&mut self, frame: &[u8]) -> Result<bool, Fault> {
        if !(14..=MAX_FRAME).contains(&frame.len()) {
            return Err(Fault::Device);
        }
        let received = self.net.receive(frame, self.base, &mut self.ram);
        if received.is_err() {
            self.net.pci.needs_reset();
        }
        received
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_dns_identities_keep_their_order_on_restore() -> Result<(), Fault> {
        let mut net = NetDevice {
            names: vec![String::from("pkg.example"), String::from("build-2.example")],
            ..Default::default()
        };
        let restored = NetDevice::restore(&net.snapshot())?;
        assert_eq!(restored.names, net.names);
        net.names.push(String::from("PKG.example"));
        assert!(NetDevice::restore(&net.snapshot()).is_err());
        assert!(!valid_hostname("-invalid.example"));
        assert!(!valid_hostname(&format!("{}.test", "x".repeat(64))));
        Ok(())
    }
}
