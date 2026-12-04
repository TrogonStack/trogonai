mod constants;

pub(crate) use constants::MAX_QUEUE;

use crate::Fault;
use std::ops::Range;

pub(crate) struct Queue {
    pub size: u16,
    pub enabled: bool,
    pub addresses: [u64; 3],
    pub consumed: u16,
    pub used: u16,
}

impl Default for Queue {
    fn default() -> Self {
        Self {
            size: MAX_QUEUE,
            enabled: false,
            addresses: [0; 3],
            consumed: 0,
            used: 0,
        }
    }
}

fn range(base: u64, len: usize, addr: u64, size: usize) -> Result<Range<usize>, Fault> {
    let pos = addr
        .checked_sub(base)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or(Fault::Device)?;
    let end = pos.checked_add(size).filter(|v| *v <= len).ok_or(Fault::Device)?;
    Ok(pos..end)
}

pub(crate) fn word<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N], Fault> {
    bytes
        .get(at..at + N)
        .and_then(|v| v.try_into().ok())
        .ok_or(Fault::Device)
}

pub(crate) struct Descriptor {
    pub(crate) buffer: Range<usize>,
    pub(crate) writable: bool,
}

impl Queue {
    fn rings(&self, base: u64, len: usize) -> Result<[Range<usize>; 3], Fault> {
        let n = usize::from(self.size);
        if n == 0 || n > usize::from(MAX_QUEUE) || !n.is_power_of_two() {
            return Err(Fault::Device);
        }
        let [desc, avail, used] = self.addresses;
        if desc % 16 != 0 || avail % 2 != 0 || used % 4 != 0 {
            return Err(Fault::Device);
        }
        let regions = [
            range(base, len, desc, n * 16)?,
            range(base, len, avail, 4 + n * 2)?,
            range(base, len, used, 4 + n * 8)?,
        ];
        for (i, a) in regions.iter().enumerate() {
            if regions[..i].iter().any(|b| a.start < b.end && b.start < a.end) {
                return Err(Fault::Device);
            }
        }
        Ok(regions)
    }
    pub fn valid(&self, base: u64, bytes: usize) -> bool {
        self.rings(base, bytes).is_ok()
    }

    fn chain(&self, ram: &[u8], base: u64, table: &Range<usize>, mut index: u16) -> Result<Vec<Descriptor>, Fault> {
        let mut out = Vec::new();
        let mut seen = [false; MAX_QUEUE as usize];
        loop {
            if index >= self.size || std::mem::replace(&mut seen[usize::from(index)], true) {
                return Err(Fault::Device);
            }
            let at = table.start + usize::from(index) * 16;
            let address = u64::from_le_bytes(word(ram, at)?);
            let len = u32::from_le_bytes(word(ram, at + 8)?) as usize;
            let flags = u16::from_le_bytes(word(ram, at + 12)?);
            if flags & !3 != 0 {
                return Err(Fault::Device);
            }
            out.push(Descriptor {
                buffer: range(base, ram.len(), address, len)?,
                writable: flags & 2 != 0,
            });
            if flags & 1 == 0 {
                return Ok(out);
            }
            index = u16::from_le_bytes(word(ram, at + 14)?);
        }
    }

    pub(crate) fn pending(&self, base: u64, ram: &[u8]) -> Result<u16, Fault> {
        let [_, avail, _] = self.rings(base, ram.len())?;
        let count = u16::from_le_bytes(word(ram, avail.start + 2)?).wrapping_sub(self.consumed);
        if count > self.size {
            return Err(Fault::Device);
        }
        Ok(count)
    }

    pub(crate) fn front(&self, base: u64, ram: &[u8]) -> Result<Option<Chain>, Fault> {
        if self.pending(base, ram)? == 0 {
            return Ok(None);
        }
        let [table, avail, used] = self.rings(base, ram.len())?;
        let head = u16::from_le_bytes(word(ram, avail.start + 4 + usize::from(self.consumed % self.size) * 2)?);
        let buffers = self.chain(ram, base, &table, head)?;
        Ok(Some(Chain {
            head,
            buffers,
            used: used.start,
            avail: avail.start,
        }))
    }

    pub(crate) fn complete(&mut self, ram: &mut [u8], chain: Chain, bytes: u32) -> bool {
        let pos = chain.used + 4 + usize::from(self.used % self.size) * 8;
        ram[pos..pos + 4].copy_from_slice(&u32::from(chain.head).to_le_bytes());
        ram[pos + 4..pos + 8].copy_from_slice(&bytes.to_le_bytes());
        self.consumed = self.consumed.wrapping_add(1);
        self.used = self.used.wrapping_add(1);
        ram[chain.used + 2..chain.used + 4].copy_from_slice(&self.used.to_le_bytes());
        ram[chain.avail] & 1 == 0
    }
}

pub(crate) struct Chain {
    head: u16,
    used: usize,
    avail: usize,
    pub(crate) buffers: Vec<Descriptor>,
}
pub(crate) fn length(descriptors: &[Descriptor], limit: usize) -> Result<usize, Fault> {
    descriptors.iter().try_fold(0usize, |sum, d| {
        sum.checked_add(d.buffer.len())
            .filter(|n| *n <= limit)
            .ok_or(Fault::Device)
    })
}
