use super::{MAX_PRIVATE_SECTORS, MAX_TRANSFER, SECTOR};
use crate::{
    Fault,
    rom::Rom,
    virtqueue::{Descriptor, Queue, length, word},
};
use std::collections::BTreeMap;

impl Queue {
    pub fn process(
        &mut self,
        base: u64,
        ram: &mut [u8],
        disk: &mut Rom,
        overlay: &mut BTreeMap<u64, Box<[u8; SECTOR]>>,
    ) -> Result<bool, Fault> {
        let count = self.pending(base, ram)?;
        let mut interrupt = false;
        for _ in 0..count {
            let mut chain = self.front(base, ram)?.ok_or(Fault::Device)?;
            chain.buffers.retain(|d| !d.buffer.is_empty());
            let last = chain.buffers.last_mut().ok_or(Fault::Device)?;
            if !last.writable {
                return Err(Fault::Device);
            }
            last.buffer.end -= 1;
            let status = last.buffer.end;
            let (code, bytes) = execute(ram, disk, overlay, &chain.buffers).unwrap_or((1, 0));
            ram[status] = code;
            interrupt |= self.complete(ram, chain, bytes + 1);
        }
        Ok(interrupt)
    }
}

fn execute(
    ram: &mut [u8],
    disk: &mut Rom,
    overlay: &mut BTreeMap<u64, Box<[u8; SECTOR]>>,
    descriptors: &[Descriptor],
) -> Result<(u8, u32), Fault> {
    let split = descriptors.iter().position(|d| d.writable).ok_or(Fault::Device)?;
    let (readable, writable) = descriptors.split_at(split);
    if writable.iter().any(|d| !d.writable) {
        return Err(Fault::Device);
    }
    let read_len = length(readable, MAX_TRANSFER + 16)?;
    let write_len = length(writable, MAX_TRANSFER)?;
    let mut request = Vec::with_capacity(read_len);
    for d in readable {
        request.extend_from_slice(&ram[d.buffer.clone()]);
    }
    let op = u32::from_le_bytes(word(&request, 0)?);
    let sector = u64::from_le_bytes(word(&request, 8)?);
    let payload = request.get(16..).ok_or(Fault::Device)?;
    if op == 4 && payload.is_empty() && write_len == 0 {
        return Ok((0, 0));
    }
    if !matches!(op, 0 | 1 | 8) {
        return Ok((2, 0));
    }
    let len = match op {
        1 if write_len == 0 => payload.len(),
        0 | 8 if payload.is_empty() => write_len,
        _ => return Err(Fault::Device),
    };
    if op == 8 {
        let id = b"trogon-virtio-block\0";
        let mut remaining = id.as_slice();
        for d in writable {
            let n = d.buffer.len().min(remaining.len());
            ram[d.buffer.start..d.buffer.start + n].copy_from_slice(&remaining[..n]);
            remaining = &remaining[n..];
        }
        return Ok((0, (id.len() - remaining.len()) as u32));
    }
    let count = len / SECTOR;
    let end = sector.checked_add(count as u64).ok_or(Fault::Device)?;
    if len == 0 || !len.is_multiple_of(SECTOR) || end > disk.size / SECTOR as u64 {
        return Err(Fault::Device);
    }
    if op == 1 {
        let new = (sector..end).filter(|s| !overlay.contains_key(s)).count();
        if overlay.len() + new > MAX_PRIVATE_SECTORS {
            return Err(Fault::Device);
        }
        for (s, chunk) in (sector..end).zip(payload.as_chunks::<SECTOR>().0.iter()) {
            overlay.insert(s, Box::new(*chunk));
        }
        return Ok((0, 0));
    }
    let mut bytes = Vec::with_capacity(len);
    for s in sector..end {
        if let Some(value) = overlay.get(&s) {
            bytes.extend_from_slice(&value[..]);
        } else {
            for i in 0..SECTOR {
                bytes.push(disk.byte(s * SECTOR as u64 + i as u64)?);
            }
        }
    }
    let mut content = bytes.as_slice();
    for d in writable {
        let (part, rest) = content.split_at(d.buffer.len());
        ram[d.buffer.clone()].copy_from_slice(part);
        content = rest;
    }
    Ok((0, len as u32))
}
