mod constants;

use constants::PAGE;

use super::{GpuConfig, GpuDevice};
use crate::{
    Fault,
    virtio_pci::{GPU, Transport, take},
};

impl GpuDevice {
    pub fn snapshot(&self) -> Vec<u8> {
        if self.busy() {
            return b"BUSY".to_vec();
        }
        let mut out = b"GPU1".to_vec();
        self.config.encode(&mut out);
        self.pci.encode(&mut out);
        out.extend(self.shm_bar.to_le_bytes());
        out.extend(self.generation.to_le_bytes());
        out.extend(self.sequence.to_le_bytes());
        for (i, page) in self.shm.as_chunks::<PAGE>().0.iter().enumerate() {
            if page.iter().any(|b| *b != 0) {
                out.extend((i as u32).to_le_bytes());
                out.extend(page);
            }
        }
        out
    }
    pub fn restore(mut src: &[u8], base: u64, ram_len: usize) -> Result<Self, Fault> {
        if &take::<4>(&mut src)? != b"GPU1" {
            return Err(Fault::Snapshot);
        }
        let config = GpuConfig::decode(&mut src)?;
        let pci = Transport::decode(&mut src, &GPU)?;
        pci.validate_ram(base, ram_len)?;
        let mut gpu = Self::new(config)?;
        gpu.pci = pci;
        gpu.shm_bar = u64::from_le_bytes(take(&mut src)?);
        gpu.generation = u32::from_le_bytes(take(&mut src)?);
        gpu.sequence = u64::from_le_bytes(take(&mut src)?);
        if gpu.shm_bar & !gpu.shm_mask() != 0 || !src.len().is_multiple_of(PAGE + 4) {
            return Err(Fault::Snapshot);
        }
        let mut last = None;
        while !src.is_empty() {
            let index = u32::from_le_bytes(take(&mut src)?) as usize;
            if index >= gpu.shm.len() / PAGE || last.is_some_and(|l| l >= index) {
                return Err(Fault::Snapshot);
            }
            let (bytes, tail) = src.split_at_checked(PAGE).ok_or(Fault::Snapshot)?;
            src = tail;
            gpu.shm[index * PAGE..(index + 1) * PAGE].copy_from_slice(bytes);
            last = Some(index);
        }
        Ok(gpu)
    }
}
