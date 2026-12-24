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

#[test]
fn error_messages_preserve_tags_and_wrapper_versions() {
    let cases = [
        (MetalLibraryError::InvalidHeader, "invalid Metal library header"),
        (MetalLibraryError::InvalidSection, "invalid Metal library section range"),
        (
            MetalLibraryError::InvalidFunctionDirectory,
            "invalid Metal function directory",
        ),
        (
            MetalLibraryError::InvalidTag(*b"NAME"),
            "invalid Metal function tag \"NAME\"",
        ),
        (
            MetalLibraryError::InvalidTag([0xff; 4]),
            "invalid Metal function tag \"?\"",
        ),
        (
            MetalLibraryError::MissingTag(*b"TYPE"),
            "missing Metal function tag \"TYPE\"",
        ),
        (
            MetalLibraryError::MissingTag([0xff; 4]),
            "missing Metal function tag \"?\"",
        ),
        (MetalLibraryError::InvalidName, "invalid Metal function name"),
        (
            MetalLibraryError::DuplicateKernel,
            "duplicate Metal compute kernel name",
        ),
        (
            MetalLibraryError::InvalidBitcodeRange,
            "invalid Metal function bitcode range",
        ),
        (
            MetalLibraryError::InvalidBitcode,
            "invalid LLVM bitstream header or alignment",
        ),
        (
            MetalLibraryError::UnsupportedBitcodeWrapper(u32::MAX),
            "unsupported LLVM bitcode wrapper version 4294967295",
        ),
    ];
    for (error, expected) in cases {
        assert_eq!(error.to_string(), expected);
        assert!(std::error::Error::source(&error).is_none());
    }
}
