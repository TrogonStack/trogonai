//! The machine's own source of unguessable bytes.

use std::fs::File;
use std::io::{self, Read};
use std::sync::Mutex;

use trogonai_harness_host::Entropy;

mod constants;
use constants::SOURCE;

/// Entropy read from the kernel.
///
/// The handle is opened once and kept, because a name that has to be unguessable
/// is wanted at moments when the process may already be out of descriptors, and
/// failing to open a device is a worse answer than having opened it early.
#[derive(Debug)]
pub struct SystemEntropy {
    source: Mutex<File>,
}

impl SystemEntropy {
    /// Opens the kernel's entropy device.
    ///
    /// # Errors
    ///
    /// Whatever opening `/dev/urandom` failed with. A host that cannot open it
    /// has no business naming files nothing else may collide with, so this is
    /// reported at startup rather than at the first name.
    pub fn open() -> io::Result<Self> {
        Ok(Self {
            source: Mutex::new(File::open(SOURCE)?),
        })
    }
}

impl Entropy for SystemEntropy {
    /// # Panics
    ///
    /// Panics when the kernel's entropy device stops answering.
    #[expect(
        clippy::expect_used,
        reason = "the trait has no way to report a failure, and handing out unfilled bytes would be worse than stopping"
    )]
    fn fill(&self, bytes: &mut [u8]) {
        self.source
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .read_exact(bytes)
            .expect("the kernel's entropy device always answers");
    }
}

#[cfg(test)]
mod tests;
