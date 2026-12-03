use crate::Fault;

pub(crate) struct Image {
    pub base: u64,
    pub entry: u64,
    pub ram: Vec<u8>,
}

fn bytes<const N: usize>(data: &[u8], at: usize) -> Result<[u8; N], Fault> {
    data.get(at..at.checked_add(N).ok_or(Fault::Image)?)
        .and_then(|slice| slice.try_into().ok())
        .ok_or(Fault::Image)
}

fn u32_at(data: &[u8], at: usize) -> Result<u32, Fault> {
    Ok(u32::from_le_bytes(bytes(data, at)?))
}

fn u64_at(data: &[u8], at: usize) -> Result<u64, Fault> {
    Ok(u64::from_le_bytes(bytes(data, at)?))
}

pub(crate) fn load(data: &[u8], memory: usize) -> Result<Image, Fault> {
    if data.get(56..60) == Some(b"ARM\x64") {
        let flags = u64_at(data, 24)?;
        if flags & 1 != 0 {
            return Err(Fault::Image);
        }
        let size = u64_at(data, 16)?;
        let offset = if size == 0 { 0x80000 } else { u64_at(data, 8)? };
        let offset = usize::try_from(offset).map_err(|_| Fault::Image)?;
        let needed = data.len().max(usize::try_from(size).map_err(|_| Fault::Image)?);
        if offset.checked_add(needed).is_none_or(|end| end > memory) {
            return Err(Fault::Image);
        }
        let base = 0x4000_0000;
        let mut ram = vec![0; memory];
        ram[offset..offset + data.len()].copy_from_slice(data);
        return Ok(Image {
            base,
            entry: base + offset as u64,
            ram,
        });
    }
    if u32_at(data, 0)? != 0xfeed_facf || u32_at(data, 4)? != 0x0100_000c || u32_at(data, 12)? != 2 {
        return Err(Fault::Image);
    }
    let mut commands = data
        .get(32..32_usize.checked_add(u32_at(data, 20)? as usize).ok_or(Fault::Image)?)
        .ok_or(Fault::Image)?;
    let mut segments = Vec::new();
    let mut entry_file = None;
    let mut thread_pc = None;
    for _ in 0..u32_at(data, 16)? {
        let size = u32_at(commands, 4)? as usize;
        if size < 8 {
            return Err(Fault::Image);
        }
        let cmd = commands.get(..size).ok_or(Fault::Image)?;
        match u32_at(cmd, 0)? {
            0x19 => {
                let vmaddr = u64_at(cmd, 24)?;
                let vmsize = u64_at(cmd, 32)?;
                let fileoff = u64_at(cmd, 40)?;
                let filesize = u64_at(cmd, 48)?;
                let prot = u32_at(cmd, 60)?;
                if filesize > vmsize {
                    return Err(Fault::Image);
                }
                if vmsize != 0 && prot != 0 {
                    segments.push((vmaddr, vmsize, fileoff, filesize, prot));
                }
            }
            0x8000_0028 => entry_file = Some(u64_at(cmd, 8)?),
            5 if u32_at(cmd, 8)? == 6 && u32_at(cmd, 12)? == 68 => thread_pc = Some(u64_at(cmd, 16 + 32 * 8)?),
            _ => {}
        }
        commands = &commands[size..];
    }
    if !commands.is_empty() {
        return Err(Fault::Image);
    }
    let base = segments.iter().map(|s| s.0).min().ok_or(Fault::Image)?;
    let mut ram = vec![0; memory];
    let mut entry = None;
    for (addr, size, fileoff, filesz, prot) in segments {
        let dst = usize::try_from(addr - base).map_err(|_| Fault::Image)?;
        let end = addr.checked_add(size).ok_or(Fault::Image)?;
        if end - base > memory as u64 {
            return Err(Fault::Image);
        }
        let file_end = fileoff.checked_add(filesz).ok_or(Fault::Image)?;
        let source = data
            .get(
                usize::try_from(fileoff).map_err(|_| Fault::Image)?
                    ..usize::try_from(file_end).map_err(|_| Fault::Image)?,
            )
            .ok_or(Fault::Image)?;
        ram[dst..dst + source.len()].copy_from_slice(source);
        if prot & 4 != 0 {
            if let Some(offset) = entry_file.filter(|x| (fileoff..file_end).contains(x)) {
                entry = Some(addr + (offset - fileoff));
            }
            if let Some(pc) = thread_pc.filter(|x| (addr..end).contains(x)) {
                entry = Some(pc);
            }
        }
    }
    let entry = entry.filter(|pc| pc & 3 == 0).ok_or(Fault::Image)?;
    Ok(Image { base, entry, ram })
}
