/// A byte buffer that keeps at most `cap` bytes and remembers whether it dropped any.
#[derive(Debug)]
pub struct CappedBuffer {
    data: Vec<u8>,
    cap: usize,
    truncated: bool,
}

impl CappedBuffer {
    pub fn new(cap: usize) -> Self {
        Self {
            data: Vec::new(),
            cap,
            truncated: false,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) {
        let room = self.cap.saturating_sub(self.data.len());
        let keep = chunk.len().min(room);
        if keep < chunk.len() {
            self.truncated = true;
        }
        if let Some(head) = chunk.get(..keep) {
            self.data.extend_from_slice(head);
        }
    }

    /// Returns the kept bytes and the truncation flag, leaving the buffer empty.
    pub fn take(&mut self) -> (Vec<u8>, bool) {
        let truncated = std::mem::take(&mut self.truncated);
        (std::mem::take(&mut self.data), truncated)
    }
}

#[cfg(test)]
mod tests;
