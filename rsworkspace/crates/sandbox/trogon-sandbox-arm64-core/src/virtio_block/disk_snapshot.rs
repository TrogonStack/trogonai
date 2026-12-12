use std::collections::BTreeMap;

use super::{BlockDevice, MAX_PRIVATE_SECTORS, SECTOR};
use crate::{Fault, virtio_pci::take};

impl BlockDevice {
    pub(crate) fn disk_snapshot(&self) -> Vec<u8> {
        let mut output = Vec::with_capacity(20 + self.sectors.len() * (8 + SECTOR));
        output.extend_from_slice(b"TRGDSK01");
        output.extend_from_slice(&self.capacity.to_le_bytes());
        output.extend_from_slice(&(self.sectors.len() as u32).to_le_bytes());
        for (index, bytes) in &self.sectors {
            output.extend_from_slice(&index.to_le_bytes());
            output.extend_from_slice(&bytes[..]);
        }
        output
    }

    pub(crate) fn restore_disk_snapshot(&mut self, mut input: &[u8]) -> Result<(), Fault> {
        if &take::<8>(&mut input)? != b"TRGDSK01" || u64::from_le_bytes(take(&mut input)?) != self.capacity {
            return Err(Fault::Snapshot);
        }
        let count = u32::from_le_bytes(take(&mut input)?) as usize;
        if count > MAX_PRIVATE_SECTORS || input.len() != count * (8 + SECTOR) {
            return Err(Fault::Snapshot);
        }
        let mut sectors = BTreeMap::new();
        for _ in 0..count {
            let index = u64::from_le_bytes(take(&mut input)?);
            if index >= self.capacity || sectors.last_key_value().is_some_and(|(last, _)| *last >= index) {
                return Err(Fault::Snapshot);
            }
            sectors.insert(index, Box::new(take(&mut input)?));
        }
        self.sectors = sectors;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
