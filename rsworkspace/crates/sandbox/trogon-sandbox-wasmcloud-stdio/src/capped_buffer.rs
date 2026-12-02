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
mod tests {
    use super::*;

    #[test]
    fn keeps_everything_under_the_cap() {
        let mut b = CappedBuffer::new(8);
        b.push(b"abc");
        b.push(b"de");
        assert_eq!(b.take(), (b"abcde".to_vec(), false));
    }

    #[test]
    fn exactly_the_cap_is_not_truncated() {
        let mut b = CappedBuffer::new(4);
        b.push(b"abcd");
        assert_eq!(b.take(), (b"abcd".to_vec(), false));
    }

    #[test]
    fn drops_the_overflow_and_flags_it() {
        let mut b = CappedBuffer::new(4);
        b.push(b"abc");
        b.push(b"defg");
        b.push(b"h");
        assert_eq!(b.take(), (b"abcd".to_vec(), true));
    }

    #[test]
    fn zero_cap_keeps_nothing() {
        let mut b = CappedBuffer::new(0);
        b.push(b"x");
        assert_eq!(b.take(), (Vec::new(), true));
    }

    #[test]
    fn empty_push_never_truncates() {
        let mut b = CappedBuffer::new(0);
        b.push(b"");
        assert_eq!(b.take(), (Vec::new(), false));
    }

    #[test]
    fn take_resets_for_the_next_run() {
        let mut b = CappedBuffer::new(2);
        b.push(b"abc");
        let _ = b.take();
        b.push(b"z");
        assert_eq!(b.take(), (b"z".to_vec(), false));
    }
}
