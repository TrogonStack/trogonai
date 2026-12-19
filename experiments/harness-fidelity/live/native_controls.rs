//! Inputs for isolated examples. Never linked into either installed command.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use trogonai_harness_host::Entropy;
use trogonai_harness_host::private_state::LeafName;

pub(super) struct SessionEntropy {
    pub(super) source: Arc<dyn Entropy>,
    pub(super) bytes: [u8; 9],
    pub(super) used: AtomicBool,
}

impl Entropy for SessionEntropy {
    fn fill(&self, buf: &mut [u8]) {
        if buf.len() == self.bytes.len() && !self.used.swap(true, Ordering::Relaxed) {
            buf.copy_from_slice(&self.bytes);
        } else {
            self.source.fill(buf);
        }
    }
}

pub(super) fn inputs() -> Option<([u8; 9], LeafName)> {
    let mut args = std::env::args().skip(1);
    if args.next()? != "--fixture" {
        return None;
    }
    let (bytes, name): ([u8; 9], String) = serde_json::from_str(&args.next()?).ok()?;
    Some((bytes, LeafName::new(name).ok()?))
}

pub(super) fn stopwatch() -> Box<dyn FnOnce() -> Duration> {
    let start = Instant::now();
    Box::new(move || Duration::from_secs(start.elapsed().as_secs()))
}
