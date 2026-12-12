use crate::{Fault, virtio_pci::take};

#[derive(Clone, PartialEq, Eq)]
pub struct GpuConfig {
    pub label: String,
    pub shared_mib: u32,
    pub max_buffer: u64,
    pub threads: [u32; 3],
    pub local_memory: u32,
    pub alignment: u32,
    pub grid: u32,
    pub binary_libraries: bool,
}
impl GpuConfig {
    pub fn validate(&self) -> Result<(), Fault> {
        if self.label.is_empty()
            || self.label.len() > 127
            || self.label.as_bytes().contains(&0)
            || !(16..=256).contains(&self.shared_mib)
            || self.max_buffer == 0
            || self.max_buffer > self.shared_bytes() as u64
            || self.threads.contains(&0)
            || self.local_memory == 0
            || !self.alignment.is_power_of_two()
            || self.grid == 0
        {
            return Err(Fault::Device);
        }
        Ok(())
    }
    pub fn shared_bytes(&self) -> usize {
        self.shared_mib as usize * 1048576
    }
    pub fn registers(&self) -> [u8; 64] {
        let mut b = [0; 64];
        b[0..4].copy_from_slice(&0x4b4d544cu32.to_le_bytes());
        b[4..8].copy_from_slice(&1u32.to_le_bytes());
        b[8..12].copy_from_slice(&16384u32.to_le_bytes());
        let flags = 1 | (u32::from(self.binary_libraries) << 1) | (1 << 4);
        b[12..16].copy_from_slice(&flags.to_le_bytes());
        b[16..24].copy_from_slice(&self.max_buffer.to_le_bytes());
        b[24..32].copy_from_slice(&(self.shared_bytes() as u64).to_le_bytes());
        b[32..40].copy_from_slice(&(self.shared_bytes() as u64).to_le_bytes());
        for (i, v) in self.threads.iter().enumerate() {
            b[40 + i * 4..44 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        b[52..56].copy_from_slice(&self.local_memory.to_le_bytes());
        b[56..64].copy_from_slice(&1u64.to_le_bytes());
        b
    }
    pub fn info(&self) -> Vec<u8> {
        let cfg = self.registers();
        let mut b = vec![0; 256];
        b[..self.label.len()].copy_from_slice(self.label.as_bytes());
        b[128..136].copy_from_slice(&cfg[56..64]);
        b[136..160].copy_from_slice(&cfg[16..40]);
        b[168..184].copy_from_slice(&cfg[40..56]);
        b[184..192].copy_from_slice(&cfg[8..16]);
        b
    }
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.label.len() as u8 | (u8::from(self.binary_libraries) << 7));
        out.extend(self.label.as_bytes());
        out.extend(self.shared_mib.to_le_bytes());
        out.extend(self.max_buffer.to_le_bytes());
        for v in self.threads {
            out.extend(v.to_le_bytes());
        }
        for v in [self.local_memory, self.alignment, self.grid] {
            out.extend(v.to_le_bytes());
        }
    }
    pub fn decode(src: &mut &[u8]) -> Result<Self, Fault> {
        let [n] = take(src)?;
        let (label, tail) = src.split_at_checked(usize::from(n & 127)).ok_or(Fault::Snapshot)?;
        let label = std::str::from_utf8(label).map_err(|_| Fault::Snapshot)?.to_owned();
        *src = tail;
        let v = Self {
            label,
            shared_mib: u32::from_le_bytes(take(src)?),
            max_buffer: u64::from_le_bytes(take(src)?),
            threads: [
                u32::from_le_bytes(take(src)?),
                u32::from_le_bytes(take(src)?),
                u32::from_le_bytes(take(src)?),
            ],
            local_memory: u32::from_le_bytes(take(src)?),
            alignment: u32::from_le_bytes(take(src)?),
            grid: u32::from_le_bytes(take(src)?),
            binary_libraries: n & 128 != 0,
        };
        v.validate()?;
        Ok(v)
    }
}
