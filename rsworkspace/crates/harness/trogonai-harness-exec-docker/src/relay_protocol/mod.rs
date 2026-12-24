use std::io::{self, Read, Write};

mod constants;

pub(crate) use constants::{MAX_CONNECTIONS, MAX_FRAME};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Frame {
    Ready,
    Open(u32),
    Data(u32, Vec<u8>),
    Close(u32),
}

pub(crate) fn read(reader: &mut impl Read) -> io::Result<Frame> {
    let mut header = [0; 9];
    reader.read_exact(&mut header)?;
    let id = u32::from_be_bytes(header[1..5].try_into().expect("id"));
    let length = u32::from_be_bytes(header[5..9].try_into().expect("length")) as usize;
    if length > MAX_FRAME
        || (header[0] != 2 && length != 0)
        || (header[0] == 0 && id != 0)
        || (header[0] != 0 && id == 0)
    {
        return Err(io::Error::other("invalid egress frame"));
    }
    match header[0] {
        0 => Ok(Frame::Ready),
        1 => Ok(Frame::Open(id)),
        2 => {
            let mut data = vec![0; length];
            reader.read_exact(&mut data)?;
            Ok(Frame::Data(id, data))
        }
        3 => Ok(Frame::Close(id)),
        _ => Err(io::Error::other("unknown egress frame")),
    }
}

pub(crate) fn write(writer: &mut impl Write, frame: &Frame) -> io::Result<()> {
    let (kind, id, bytes): (u8, u32, &[u8]) = match frame {
        Frame::Ready => (0, 0, &[]),
        Frame::Open(id) => (1, *id, &[]),
        Frame::Data(id, data) => (2, *id, data),
        Frame::Close(id) => (3, *id, &[]),
    };
    if bytes.len() > MAX_FRAME {
        return Err(io::Error::other("egress frame exceeds limit"));
    }
    writer.write_all(&[kind])?;
    writer.write_all(&id.to_be_bytes())?;
    writer.write_all(&(bytes.len() as u32).to_be_bytes())?;
    writer.write_all(bytes)?;
    writer.flush()
}

#[cfg(test)]
mod tests;
