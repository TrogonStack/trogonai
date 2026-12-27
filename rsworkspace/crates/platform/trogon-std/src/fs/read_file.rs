use std::io;
use std::path::Path;

pub trait ReadFile {
    fn read_to_string(&self, path: &Path) -> io::Result<String>;

    /// Reads at most `max_bytes + 1` bytes so callers can reject an oversized
    /// file without retaining its full contents.
    ///
    /// Implementations that cannot provide a bounded read keep the existing
    /// read behavior and apply the same size check after the read.
    fn read_to_string_limited(&self, path: &Path, max_bytes: usize) -> io::Result<String> {
        let contents = self.read_to_string(path)?;
        if contents.len() > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "file exceeds the read limit",
            ));
        }
        Ok(contents)
    }
}
