use std::io::{self, Read, Write};

use crate::constants::{CONTROL_DISK_MAGIC as MAGIC, CONTROL_DISK_SIZE as DISK_SIZE};

/// Boot-only material. The lease worker keeps its own private key off this disk.
pub struct ControlDisk {
    pub worker_ca: Vec<u8>,
    pub guest_cert: Vec<u8>,
    pub guest_pkcs8: Vec<u8>,
}

impl ControlDisk {
    pub const SIZE: usize = DISK_SIZE;

    pub fn has_header(sector: &[u8]) -> bool {
        sector.starts_with(MAGIC)
    }

    /// A fixed sector-aligned record also works on raw Darwin block devices.
    pub fn write_to(&self, mut dest: impl Write) -> io::Result<()> {
        let mut record = Vec::with_capacity(DISK_SIZE);
        record.extend_from_slice(MAGIC);
        for field in [&self.worker_ca, &self.guest_cert, &self.guest_pkcs8] {
            if field.is_empty() || field.len() > DISK_SIZE - record.len() - 4 {
                return Err(invalid());
            }
            record.extend_from_slice(&(u32::try_from(field.len()).map_err(|_| invalid())?).to_be_bytes());
            record.extend_from_slice(field);
            if record.len() > DISK_SIZE - 4 {
                return Err(invalid());
            }
        }
        record.resize(DISK_SIZE, 0);
        dest.write_all(&record)
    }

    pub fn read_from(mut source: impl Read) -> io::Result<Self> {
        let mut record = vec![0; DISK_SIZE];
        source.read_exact(&mut record)?;
        let mut bytes = record.strip_prefix(MAGIC).ok_or_else(invalid)?;
        let mut field = || -> io::Result<Vec<u8>> {
            let (size, rest) = bytes.split_at_checked(4).ok_or_else(invalid)?;
            let size = u32::from_be_bytes(size.try_into().map_err(|_| invalid())?) as usize;
            let (value, rest) = rest.split_at_checked(size).ok_or_else(invalid)?;
            if value.is_empty() {
                return Err(invalid());
            }
            bytes = rest;
            Ok(value.to_vec())
        };
        let result = Self {
            worker_ca: field()?,
            guest_cert: field()?,
            guest_pkcs8: field()?,
        };
        if bytes.iter().any(|&byte| byte != 0) {
            return Err(invalid());
        }
        Ok(result)
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid guest control disk")
}
