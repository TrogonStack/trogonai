use super::{BlockDevice, MAX_PRIVATE_SECTORS, SECTOR};
use crate::{
    Fault,
    virtio_pci::{BLOCK, Transport, take},
};
use std::collections::BTreeMap;
impl BlockDevice {
    pub(crate) fn snapshot(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"BLK1");
        out.extend_from_slice(&self.capacity.to_le_bytes());
        self.pci.encode(&mut out);
        out.extend_from_slice(&(self.sectors.len() as u32).to_le_bytes());
        for (index, bytes) in &self.sectors {
            out.extend_from_slice(&index.to_le_bytes());
            out.extend_from_slice(&bytes[..]);
        }
        out
    }

    pub(crate) fn restore(mut src: &[u8]) -> Result<Self, Fault> {
        if &take::<4>(&mut src)? != b"BLK1" {
            return Err(Fault::Snapshot);
        }
        let capacity = u64::from_le_bytes(take(&mut src)?);
        let pci = Transport::decode(&mut src, &BLOCK)?;
        let entries = u32::from_le_bytes(take(&mut src)?) as usize;
        if entries > MAX_PRIVATE_SECTORS || src.len() != entries * (8 + SECTOR) {
            return Err(Fault::Snapshot);
        }
        let mut sectors = BTreeMap::new();
        for _ in 0..entries {
            let index = u64::from_le_bytes(take(&mut src)?);
            if index >= capacity || sectors.last_key_value().is_some_and(|(last, _)| *last >= index) {
                return Err(Fault::Snapshot);
            }
            sectors.insert(index, Box::new(take(&mut src)?));
        }
        Ok(Self { capacity, pci, sectors })
    }
    pub(crate) fn validate_ram(&self, base: u64, len: usize) -> Result<(), Fault> {
        self.pci.validate_ram(base, len)
    }
}
