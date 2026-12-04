#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid compute command")]
    Invalid,
    #[error("unsupported compute command")]
    Unsupported,
    #[error("compute command limit exceeded")]
    Limit,
}
struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn slice(&self, at: usize, n: usize) -> Result<&'a [u8], Error> {
        self.0
            .get(at..at.checked_add(n).ok_or(Error::Invalid)?)
            .ok_or(Error::Invalid)
    }
    fn u16(&self, at: usize) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(
            self.slice(at, 2)?.try_into().map_err(|_| Error::Invalid)?,
        ))
    }
    fn u32(&self, at: usize) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(
            self.slice(at, 4)?.try_into().map_err(|_| Error::Invalid)?,
        ))
    }
    fn u64(&self, at: usize) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(
            self.slice(at, 8)?.try_into().map_err(|_| Error::Invalid)?,
        ))
    }
    fn size(&self, at: usize) -> Result<usize, Error> {
        usize::try_from(self.u64(at)?).map_err(|_| Error::Invalid)
    }
}
pub enum Command {
    Begin,
    End,
    Pipeline(u64),
    Buffer {
        index: u32,
        handle: u64,
        offset: usize,
    },
    Offset {
        index: u32,
        offset: usize,
    },
    Bytes {
        index: u32,
        bytes: Vec<u8>,
    },
    ThreadgroupMemory(u32),
    Dispatch {
        grid: [u32; 3],
        group: [u32; 3],
        as_threads: bool,
    },
    Copy {
        src: u64,
        from: usize,
        dst: u64,
        to: usize,
        count: usize,
    },
    Fill {
        dst: u64,
        offset: usize,
        count: usize,
        value: u8,
    },
}

fn dimensions(record: &Reader<'_>, start: usize) -> Result<[u32; 3], Error> {
    let mut dimensions = [0; 3];
    for (axis, size) in dimensions.iter_mut().enumerate() {
        *size = u32::try_from(record.u64(start + axis * 8)?).map_err(|_| Error::Invalid)?;
    }
    Ok(dimensions)
}

pub fn next_command(input: &mut &[u8]) -> Result<Command, Error> {
    let header = Reader(input);
    let kind = header.u16(0)?;
    let length = usize::try_from(header.u32(4)?).map_err(|_| Error::Invalid)?;
    if length < 8 || !length.is_multiple_of(8) {
        return Err(Error::Invalid);
    }
    let (bytes, remaining) = input.split_at_checked(length).ok_or(Error::Invalid)?;
    let record = Reader(bytes);
    let command = match kind {
        1 | 20 => Command::Begin,
        2 | 11 => Command::End,
        3 => Command::Pipeline(record.u64(8)?),
        4 => Command::Buffer {
            index: record.u32(8)?,
            handle: record.u64(16)?,
            offset: record.size(24)?,
        },
        5 => Command::Offset {
            index: record.u32(8)?,
            offset: record.size(16)?,
        },
        6 => {
            let index = record.u32(8)?;
            let count = usize::try_from(record.u32(12)?).map_err(|_| Error::Invalid)?;
            Command::Bytes {
                index,
                bytes: record.slice(16, count)?.to_vec(),
            }
        }
        7 => {
            if record.u32(8)? != 0 {
                return Err(Error::Unsupported);
            }
            Command::ThreadgroupMemory(record.u32(12)?)
        }
        8 | 9 => Command::Dispatch {
            grid: dimensions(&record, 8)?,
            group: dimensions(&record, 32)?,
            as_threads: kind == 9,
        },
        21 => {
            let from = record.size(16)?;
            let to = record.size(32)?;
            let count = record.size(40)?;
            from.checked_add(count).ok_or(Error::Invalid)?;
            to.checked_add(count).ok_or(Error::Invalid)?;
            Command::Copy {
                src: record.u64(8)?,
                from,
                dst: record.u64(24)?,
                to,
                count,
            }
        }
        22 => {
            let offset = record.size(16)?;
            let count = record.size(24)?;
            offset.checked_add(count).ok_or(Error::Invalid)?;
            Command::Fill {
                dst: record.u64(8)?,
                offset,
                count,
                value: record.u32(32)? as u8,
            }
        }
        _ => return Err(Error::Unsupported),
    };
    *input = remaining;
    Ok(command)
}

pub fn decode(mut bytes: &[u8]) -> Result<Vec<Command>, Error> {
    let mut commands = Vec::new();
    while !bytes.is_empty() {
        if commands.len() == 4096 {
            return Err(Error::Limit);
        }
        commands.push(next_command(&mut bytes)?);
    }
    Ok(commands)
}
