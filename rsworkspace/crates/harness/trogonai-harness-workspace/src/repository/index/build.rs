use super::HashFormat;

/// One entry of an index a test builds.
pub(crate) struct TestEntry<'a> {
    pub(crate) path: &'a str,
    pub(crate) mode: u32,
    pub(crate) stage: u16,
}

impl<'a> TestEntry<'a> {
    pub(crate) const fn file(path: &'a str) -> Self {
        Self {
            path,
            mode: 0o100_644,
            stage: 0,
        }
    }

    pub(crate) const fn with_mode(path: &'a str, mode: u32) -> Self {
        Self { path, mode, stage: 0 }
    }

    pub(crate) const fn gitlink(path: &'a str) -> Self {
        Self::with_mode(path, 0o160_000)
    }
}

/// Builds an index the way git lays it out.
pub(crate) fn build_index(version: u32, hash: HashFormat, entries: &[TestEntry<'_>], extensions: &[u8]) -> Vec<u8> {
    let hash_len = hash.len();
    let mut out = b"DIRC".to_vec();
    out.extend_from_slice(&version.to_be_bytes());
    out.extend_from_slice(&u32::try_from(entries.len()).unwrap().to_be_bytes());
    let mut previous: &str = "";
    for entry in entries {
        let start = out.len();
        out.extend_from_slice(&[0; 24]);
        out.extend_from_slice(&entry.mode.to_be_bytes());
        out.extend(std::iter::repeat_n(0, 12 + hash_len));
        let name_len = u16::try_from(entry.path.len().min(0xfff)).unwrap();
        out.extend_from_slice(&((entry.stage << 12) | name_len).to_be_bytes());
        if version == 4 {
            let common = previous
                .bytes()
                .zip(entry.path.bytes())
                .take_while(|(left, right)| left == right)
                .count();
            append_varint(&mut out, previous.len() - common);
            out.extend_from_slice(&entry.path.as_bytes()[common..]);
            out.push(0);
        } else {
            out.extend_from_slice(entry.path.as_bytes());
            let fixed = out.len() - start - entry.path.len();
            let size = (fixed + entry.path.len() + 8) & !7;
            out.extend(std::iter::repeat_n(0, size - (out.len() - start)));
        }
        previous = entry.path;
    }
    out.extend_from_slice(extensions);
    out.extend(std::iter::repeat_n(0xab, hash_len));
    out
}

fn append_varint(out: &mut Vec<u8>, value: usize) {
    let mut buffer = [0_u8; 16];
    let mut pos = buffer.len() - 1;
    let mut remaining = value;
    buffer[pos] = u8::try_from(remaining & 0x7f).unwrap();
    loop {
        remaining >>= 7;
        if remaining == 0 {
            break;
        }
        remaining -= 1;
        pos -= 1;
        buffer[pos] = u8::try_from(0x80 | (remaining & 0x7f)).unwrap();
    }
    out.extend_from_slice(&buffer[pos..]);
}
