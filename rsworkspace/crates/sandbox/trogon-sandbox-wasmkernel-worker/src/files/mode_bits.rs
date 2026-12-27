use trogon_sandbox_contract::FileKind;

/// The `st_mode` of an entry: its type and its permissions.
#[derive(Debug, Clone, Copy)]
pub(super) struct ModeBits(u32);

impl ModeBits {
    pub(super) fn from_hex(text: &str) -> Option<Self> {
        u32::from_str_radix(text, 16).ok().map(Self)
    }

    pub(super) fn kind(self) -> FileKind {
        match self.0 & 0o170_000 {
            0o100_000 => FileKind::File,
            0o040_000 => FileKind::Directory,
            0o120_000 => FileKind::Symlink,
            _ => FileKind::Other,
        }
    }

    pub(super) fn permissions(self) -> u32 {
        self.0 & 0o7777
    }
}
