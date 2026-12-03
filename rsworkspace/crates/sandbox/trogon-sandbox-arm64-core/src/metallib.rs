mod constants;

use constants::{COMPUTE, HEADER_BYTES, RAW_MAGIC, WRAPPER_MAGIC};

use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MetalLibraryError {
    #[error("invalid Metal library header")]
    InvalidHeader,
    #[error("invalid Metal library section range")]
    InvalidSection,
    #[error("invalid Metal function directory")]
    InvalidFunctionDirectory,
    #[error("invalid Metal function tag {:?}", std::str::from_utf8(.0).unwrap_or("?"))]
    InvalidTag([u8; 4]),
    #[error("missing Metal function tag {:?}", std::str::from_utf8(.0).unwrap_or("?"))]
    MissingTag([u8; 4]),
    #[error("invalid Metal function name")]
    InvalidName,
    #[error("duplicate Metal compute kernel name")]
    DuplicateKernel,
    #[error("invalid Metal function bitcode range")]
    InvalidBitcodeRange,
    #[error("invalid LLVM bitstream header or alignment")]
    InvalidBitcode,
    #[error("unsupported LLVM bitcode wrapper version {0}")]
    UnsupportedBitcodeWrapper(u32),
}

#[derive(Debug)]
pub struct ComputeKernel<'a> {
    name: &'a str,
    bitcode: &'a [u8],
}

impl<'a> ComputeKernel<'a> {
    pub fn name(&self) -> &'a str {
        self.name
    }

    /// LLVM bitstream, beginning at the BC signature and excluding any wrapper or padding.
    pub fn bitcode(&self) -> &'a [u8] {
        self.bitcode
    }
}

#[derive(Debug)]
pub struct MetalLibrary<'a> {
    kernels: Vec<ComputeKernel<'a>>,
}

struct Section<'a> {
    offset: usize,
    bytes: &'a [u8],
}

impl<'a> Section<'a> {
    fn read(file: &'a [u8], header: usize, prefix: usize) -> Result<Self, MetalLibraryError> {
        let offset = index(file, header).ok_or(MetalLibraryError::InvalidSection)?;
        let size = index(file, header + 8)
            .and_then(|v| v.checked_add(prefix))
            .ok_or(MetalLibraryError::InvalidSection)?;
        let bytes = file
            .get(offset..)
            .and_then(|tail| tail.get(..size))
            .ok_or(MetalLibraryError::InvalidSection)?;
        Ok(Self { offset, bytes })
    }
}

fn index(bytes: &[u8], at: usize) -> Option<usize> {
    let word = bytes.get(at..)?.first_chunk::<8>()?;
    usize::try_from(u64::from_le_bytes(*word)).ok()
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*bytes.get(at..)?.first_chunk::<4>()?))
}

struct Function<'a> {
    name: &'a str,
    stage: u8,
    offset: usize,
    size: Option<usize>,
}

impl<'a> Function<'a> {
    fn read(mut record: &'a [u8]) -> Result<Self, MetalLibraryError> {
        let mut name = None;
        let mut stage = None;
        let mut offset = None;
        let mut size = None;
        loop {
            let (tag, rest) = record
                .split_first_chunk::<4>()
                .ok_or(MetalLibraryError::InvalidFunctionDirectory)?;
            if tag == b"ENDT" {
                if !rest.is_empty() {
                    return Err(MetalLibraryError::InvalidTag(*tag));
                }
                break;
            }
            let (len, rest) = rest
                .split_first_chunk::<2>()
                .ok_or(MetalLibraryError::InvalidTag(*tag))?;
            let (value, next) = rest
                .split_at_checked(u16::from_le_bytes(*len) as usize)
                .ok_or(MetalLibraryError::InvalidTag(*tag))?;
            match tag {
                b"NAME" if name.is_none() => {
                    let bytes = value
                        .strip_suffix(&[0])
                        .filter(|s| !s.is_empty() && !s.contains(&0))
                        .ok_or(MetalLibraryError::InvalidName)?;
                    name = Some(std::str::from_utf8(bytes).map_err(|_| MetalLibraryError::InvalidName)?);
                }
                b"TYPE" if stage.is_none() && value.len() == 1 => stage = Some(value[0]),
                b"OFFT" if offset.is_none() && value.len() == 24 => {
                    offset = Some(index(value, 16).ok_or(MetalLibraryError::InvalidBitcodeRange)?);
                }
                b"MDSZ" if size.is_none() && value.len() == 8 => {
                    size = Some(index(value, 0).ok_or(MetalLibraryError::InvalidBitcodeRange)?);
                }
                b"NAME" | b"TYPE" | b"OFFT" | b"MDSZ" => return Err(MetalLibraryError::InvalidTag(*tag)),
                _ => {}
            }
            record = next;
        }
        Ok(Self {
            name: name.ok_or(MetalLibraryError::MissingTag(*b"NAME"))?,
            stage: stage.ok_or(MetalLibraryError::MissingTag(*b"TYPE"))?,
            offset: offset.ok_or(MetalLibraryError::MissingTag(*b"OFFT"))?,
            size,
        })
    }
}

fn bitstream(module: &[u8]) -> Result<&[u8], MetalLibraryError> {
    let raw = if module.starts_with(WRAPPER_MAGIC) {
        let version = word(module, 4).ok_or(MetalLibraryError::InvalidBitcode)?;
        if version != 0 {
            return Err(MetalLibraryError::UnsupportedBitcodeWrapper(version));
        }
        let offset = word(module, 8).ok_or(MetalLibraryError::InvalidBitcode)? as usize;
        let size = word(module, 12).ok_or(MetalLibraryError::InvalidBitcode)? as usize;
        if offset < 20 || !offset.is_multiple_of(4) {
            return Err(MetalLibraryError::InvalidBitcode);
        }
        module
            .get(offset..)
            .and_then(|bytes| bytes.get(..size))
            .ok_or(MetalLibraryError::InvalidBitcodeRange)?
    } else {
        module
    };
    if !raw.starts_with(RAW_MAGIC) || !raw.len().is_multiple_of(4) {
        return Err(MetalLibraryError::InvalidBitcode);
    }
    Ok(raw)
}

impl<'a> MetalLibrary<'a> {
    pub fn parse(file: &'a [u8]) -> Result<Self, MetalLibraryError> {
        if file.len() < HEADER_BYTES || !file.starts_with(b"MTLB") || index(file, 16) != Some(file.len()) {
            return Err(MetalLibraryError::InvalidHeader);
        }
        // The directory size counts the function records. Its leading count is a separate word.
        let directory = Section::read(file, 24, 4)?;
        let public = Section::read(file, 40, 0)?;
        let private = Section::read(file, 56, 0)?;
        let modules = Section::read(file, 72, 0)?;
        let mut end = HEADER_BYTES;
        for section in [&directory, &public, &private, &modules] {
            if !section.bytes.is_empty() {
                if section.offset < end {
                    return Err(MetalLibraryError::InvalidSection);
                }
                end = section.offset + section.bytes.len();
            }
        }

        let (count, mut records) = directory
            .bytes
            .split_first_chunk::<4>()
            .ok_or(MetalLibraryError::InvalidFunctionDirectory)?;
        let mut functions = Vec::new();
        let mut boundaries = BTreeSet::from([modules.bytes.len()]);
        for _ in 0..u32::from_le_bytes(*count) {
            let len = word(records, 0).ok_or(MetalLibraryError::InvalidFunctionDirectory)? as usize;
            let (record, rest) = records
                .split_at_checked(len)
                .ok_or(MetalLibraryError::InvalidFunctionDirectory)?;
            let function = Function::read(record.get(4..).ok_or(MetalLibraryError::InvalidFunctionDirectory)?)?;
            if function.offset > modules.bytes.len() {
                return Err(MetalLibraryError::InvalidBitcodeRange);
            }
            boundaries.insert(function.offset);
            functions.push(function);
            records = rest;
        }
        if !records.is_empty() {
            return Err(MetalLibraryError::InvalidFunctionDirectory);
        }
        let mut kernels = Vec::new();
        let mut names = BTreeSet::new();
        for f in functions.into_iter().filter(|f| f.stage == COMPUTE) {
            let next = boundaries
                .range((std::ops::Bound::Excluded(f.offset), std::ops::Bound::Unbounded))
                .next()
                .copied()
                .ok_or(MetalLibraryError::InvalidBitcodeRange)?;
            let region = &modules.bytes[f.offset..next];
            let module = region
                .get(..f.size.unwrap_or(region.len()))
                .ok_or(MetalLibraryError::InvalidBitcodeRange)?;
            if !names.insert(f.name) {
                return Err(MetalLibraryError::DuplicateKernel);
            }
            kernels.push(ComputeKernel {
                name: f.name,
                bitcode: bitstream(module)?,
            });
        }
        Ok(Self { kernels })
    }

    pub fn kernels(&self) -> &[ComputeKernel<'a>] {
        &self.kernels
    }

    pub fn kernel(&self, name: &str) -> Option<&ComputeKernel<'a>> {
        self.kernels.iter().find(|kernel| kernel.name == name)
    }
}

#[cfg(test)]
mod tests;
