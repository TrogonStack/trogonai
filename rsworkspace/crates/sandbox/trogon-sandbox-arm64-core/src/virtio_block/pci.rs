use super::{BlockDevice, MAX_TRANSFER};
use crate::{rom::Rom, virtio_pci::BLOCK, virtqueue::MAX_QUEUE};
impl BlockDevice {
    pub(crate) fn pci_read(&self, offset: u64, size: usize) -> u64 {
        self.pci.pci_read(&BLOCK, offset, size)
    }
    pub(crate) fn pci_write(&mut self, offset: u64, size: usize, value: u64) {
        self.pci.pci_write(&BLOCK, offset, size, value);
    }
    pub(crate) fn bar_offset(&self, addr: u64, size: usize) -> Option<u64> {
        self.pci.bar_offset(addr, size)
    }
    pub(crate) fn bar_read(&mut self, off: u64, size: usize) -> u64 {
        let mut cfg = [0; 24];
        cfg[..8].copy_from_slice(&self.capacity.to_le_bytes());
        cfg[8..12].copy_from_slice(&((MAX_TRANSFER / usize::from(MAX_QUEUE)) as u32).to_le_bytes());
        cfg[12..16].copy_from_slice(&u32::from(MAX_QUEUE - 2).to_le_bytes());
        cfg[20..24].copy_from_slice(&512u32.to_le_bytes());
        self.pci.bar_read(off, size, BLOCK.features, &cfg)
    }
    pub(crate) fn bar_write(&mut self, off: u64, size: usize, value: u64, base: u64, ram: &mut [u8], disk: &mut Rom) {
        if self.pci.bar_write(off, size, value, BLOCK.features, base, ram.len()) == Some(0) {
            self.notify(base, ram, disk);
        }
    }
}
