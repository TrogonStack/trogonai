use std::collections::BTreeSet;

const HEADER_BYTES: usize = 88;
const COMPUTE: u8 = 2;
const RAW_MAGIC: &[u8; 4] = b"BC\xc0\xde";
const WRAPPER_MAGIC: &[u8; 4] = b"\xde\xc0\x17\x0b";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetalLibraryError {
    InvalidHeader,
    InvalidSection,
    InvalidFunctionDirectory,
    InvalidTag([u8; 4]),
    MissingTag([u8; 4]),
    InvalidName,
    DuplicateKernel,
    InvalidBitcodeRange,
    InvalidBitcode,
    UnsupportedBitcodeWrapper(u32),
}

impl std::fmt::Display for MetalLibraryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let description = match self {
            Self::InvalidHeader => "invalid Metal library header",
            Self::InvalidSection => "invalid Metal library section range",
            Self::InvalidFunctionDirectory => "invalid Metal function directory",
            Self::InvalidTag(tag) => {
                return write!(
                    f,
                    "invalid Metal function tag {:?}",
                    std::str::from_utf8(tag).unwrap_or("?")
                );
            }
            Self::MissingTag(tag) => {
                return write!(
                    f,
                    "missing Metal function tag {:?}",
                    std::str::from_utf8(tag).unwrap_or("?")
                );
            }
            Self::InvalidName => "invalid Metal function name",
            Self::DuplicateKernel => "duplicate Metal compute kernel name",
            Self::InvalidBitcodeRange => "invalid Metal function bitcode range",
            Self::InvalidBitcode => "invalid LLVM bitstream header or alignment",
            Self::UnsupportedBitcodeWrapper(version) => {
                return write!(f, "unsupported LLVM bitcode wrapper version {version}");
            }
        };
        f.write_str(description)
    }
}

impl std::error::Error for MetalLibraryError {}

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
mod tests {
    use super::*;

    fn tag(record: &mut Vec<u8>, key: &[u8; 4], data: &[u8]) {
        record.extend(key);
        record.extend((data.len() as u16).to_le_bytes());
        record.extend(data);
    }

    fn function(name: &[u8], stage: u8, offset: u64, size: Option<u64>) -> Vec<u8> {
        let mut record = vec![0; 4];
        tag(&mut record, b"NAME", name);
        tag(&mut record, b"TYPE", &[stage]);
        let mut triple = [0u8; 24];
        triple[16..].copy_from_slice(&offset.to_le_bytes());
        tag(&mut record, b"OFFT", &triple);
        if let Some(size) = size {
            tag(&mut record, b"MDSZ", &size.to_le_bytes());
        }
        tag(&mut record, b"VERS", &[2, 0, 9, 0, 4, 0, 1, 0]);
        record.extend(b"ENDT");
        let len = record.len() as u32;
        record[..4].copy_from_slice(&len.to_le_bytes());
        record
    }

    fn library(records: &[Vec<u8>], modules: &[u8]) -> Vec<u8> {
        let records_len = records.iter().map(Vec::len).sum::<usize>();
        let mut file = vec![0; HEADER_BYTES];
        file[..4].copy_from_slice(b"MTLB");
        file[4..10].copy_from_slice(&[1, 128, 2, 0, 9, 0]);
        file.extend((records.len() as u32).to_le_bytes());
        for record in records {
            file.extend(record);
        }
        file.extend(b"ENDT");
        let start = file.len();
        file.extend(modules);
        let len = file.len();
        for (at, value) in [
            (16, len),
            (24, HEADER_BYTES),
            (32, records_len),
            (40, start),
            (56, start),
            (72, start),
            (80, modules.len()),
        ] {
            file[at..at + 8].copy_from_slice(&(value as u64).to_le_bytes());
        }
        file
    }

    fn wrapper(raw: &[u8]) -> Vec<u8> {
        let mut m = WRAPPER_MAGIC.to_vec();
        for v in [0, 20, raw.len() as u32, u32::MAX] {
            m.extend(v.to_le_bytes());
        }
        m.extend(raw);
        m.extend([0; 4]);
        m
    }

    #[test]
    fn lists_only_compute_entries_and_borrows_each_raw_stream() -> Result<(), MetalLibraryError> {
        let raw = b"BC\xc0\xde\x01\x02\x03\x04";
        let second = b"BC\xc0\xde\x05\x06\x07\x08";
        let mut data = wrapper(raw);
        let offset = data.len();
        data.extend(second);
        let file = library(
            &[
                function(b"vertex\0", 0, 0, Some(offset as u64)),
                function(b"scale\0", COMPUTE, offset as u64, None),
                function(b"bias\0", COMPUTE, 0, Some(offset as u64)),
            ],
            &data,
        );
        let library = MetalLibrary::parse(&file)?;
        assert_eq!(
            library.kernels().iter().map(ComputeKernel::name).collect::<Vec<_>>(),
            ["scale", "bias"]
        );
        assert!(library.kernel("vertex").is_none());
        assert_eq!(
            library.kernel("bias").ok_or(MetalLibraryError::InvalidName)?.bitcode(),
            raw
        );
        let kernel = library.kernel("scale").ok_or(MetalLibraryError::InvalidName)?;
        assert_eq!(kernel.bitcode(), second);
        assert_eq!(kernel.bitcode().as_ptr(), file[file.len() - second.len()..].as_ptr());
        Ok(())
    }

    #[test]
    fn bitcode_cannot_extend_into_a_neighboring_module() {
        let raw = b"BC\xc0\xde\0\0\0\0";
        let mut data = wrapper(raw);
        let next = data.len() as u64;
        data.extend(raw);
        let functions = [
            function(b"a\0", COMPUTE, 0, None),
            function(b"b\0", COMPUTE, next, None),
        ];
        data[12..16].copy_from_slice(&20u32.to_le_bytes());
        assert_eq!(
            MetalLibrary::parse(&library(&functions, &data)).err(),
            Some(MetalLibraryError::InvalidBitcodeRange)
        );
        let bad_size = [
            function(b"a\0", COMPUTE, 0, Some(next + 1)),
            function(b"b\0", COMPUTE, next, None),
        ];
        assert_eq!(
            MetalLibrary::parse(&library(&bad_size, &data)).err(),
            Some(MetalLibraryError::InvalidBitcodeRange)
        );
    }

    #[test]
    fn rejects_malformed_names_bounds_and_tag_lengths() {
        let raw = b"BC\xc0\xde\0\0\0\0";
        let record = function(b"ok\0", COMPUTE, 0, Some(8));
        let valid = library(std::slice::from_ref(&record), raw);
        for cut in 0..valid.len() {
            assert!(MetalLibrary::parse(&valid[..cut]).is_err());
        }
        let mut overlap = valid.clone();
        overlap[72..80].copy_from_slice(&88u64.to_le_bytes());
        assert_eq!(
            MetalLibrary::parse(&overlap).err(),
            Some(MetalLibraryError::InvalidSection)
        );
        let mut oversized = valid;
        oversized[100..102].copy_from_slice(&u16::MAX.to_le_bytes());
        assert_eq!(
            MetalLibrary::parse(&oversized).err(),
            Some(MetalLibraryError::InvalidTag(*b"NAME"))
        );
        let repeated = library(&[record.clone(), record], raw);
        assert_eq!(
            MetalLibrary::parse(&repeated).err(),
            Some(MetalLibraryError::DuplicateKernel)
        );
        for name in [&b"no-nul"[..], b"x\0y\0", b"\xff\0", b"\0"] {
            let file = library(&[function(name, COMPUTE, 0, None)], raw);
            assert_eq!(MetalLibrary::parse(&file).err(), Some(MetalLibraryError::InvalidName));
        }
    }
}
