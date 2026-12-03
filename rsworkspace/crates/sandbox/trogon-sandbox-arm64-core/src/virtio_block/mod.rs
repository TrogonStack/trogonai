#[cfg(any(target_arch = "wasm32", test))]
mod disk_snapshot;
mod pci;
mod queue;
mod snapshot;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use crate::virtio_pci::Transport;
use crate::{Fault, rom::Rom};

const SECTOR: usize = 512;
const MAX_TRANSFER: usize = 2 << 20;
const MAX_PRIVATE_SECTORS: usize = (128 << 20) / SECTOR;
#[derive(Default)]
pub(crate) struct BlockDevice {
    capacity: u64,
    pci: Transport<1>,
    sectors: BTreeMap<u64, Box<[u8; SECTOR]>>,
}

impl BlockDevice {
    pub(crate) fn bind_capacity(&mut self, bytes: u64) -> Result<(), Fault> {
        let capacity = bytes / SECTOR as u64;
        if self.capacity != 0 && self.capacity != capacity
            || self.sectors.last_key_value().is_some_and(|(s, _)| *s >= capacity)
        {
            return Err(Fault::Device);
        }
        self.capacity = capacity;
        Ok(())
    }

    pub(crate) fn irq_asserted(&self) -> bool {
        self.pci.irq_asserted()
    }
    fn notify(&mut self, ram_base: u64, ram: &mut [u8], disk: &mut Rom) {
        if !self.pci.usable(0) {
            return;
        }
        match self.pci.queues[0].process(ram_base, ram, disk, &mut self.sectors) {
            Ok(interrupt) => self.pci.isr |= u8::from(interrupt),
            Err(_) => self.pci.needs_reset(),
        }
    }
}
