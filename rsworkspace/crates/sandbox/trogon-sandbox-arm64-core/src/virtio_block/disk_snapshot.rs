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
mod tests {
    use super::*;

    #[test]
    fn cold_disk_roundtrip_copies_sectors_without_device_state() -> Result<(), Fault> {
        let mut original = BlockDevice::default();
        original.bind_capacity(8192)?;
        original.sectors.insert(3, Box::new([73; SECTOR]));
        original.pci.isr = 1;
        let bytes = original.disk_snapshot();
        assert_eq!(bytes.len(), 20 + 8 + SECTOR);
        let mut restored = BlockDevice::default();
        restored.bind_capacity(8192)?;
        restored.restore_disk_snapshot(&bytes)?;
        assert_eq!(restored.sectors[&3][0], 73);
        assert_eq!(restored.pci.isr, 0);
        original.sectors.get_mut(&3).ok_or(Fault::Snapshot)?[0] = 12;
        assert_eq!(restored.sectors[&3][0], 73);
        Ok(())
    }

    #[test]
    fn malformed_overlays_leave_existing_disk_unchanged() -> Result<(), Fault> {
        let mut disk = BlockDevice::default();
        disk.bind_capacity(8192)?;
        disk.sectors.insert(3, Box::new([73; SECTOR]));
        let valid = disk.disk_snapshot();
        let mut cases = vec![valid[..19].to_vec(), valid[..valid.len() - 1].to_vec()];
        let mut wrong_geometry = valid.clone();
        wrong_geometry[8..16].copy_from_slice(&99_u64.to_le_bytes());
        cases.push(wrong_geometry);
        let mut out_of_range = valid.clone();
        out_of_range[20..28].copy_from_slice(&16_u64.to_le_bytes());
        cases.push(out_of_range);
        let mut duplicate = valid.clone();
        duplicate[16..20].copy_from_slice(&2_u32.to_le_bytes());
        duplicate.extend_from_slice(&valid[20..]);
        cases.push(duplicate);
        for bytes in cases {
            assert!(disk.restore_disk_snapshot(&bytes).is_err());
            assert_eq!(disk.disk_snapshot(), valid);
        }
        Ok(())
    }
}
