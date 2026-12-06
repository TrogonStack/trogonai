use std::task::Waker;

use crate::capped_buffer::CappedBuffer;
use crate::constants::STREAM_CAP_BYTES;
use crate::pending_stream::PendingStream;

/// Everything the three exports share inside one component instance.
pub struct State {
    pub stdout: CappedBuffer,
    pub stderr: CappedBuffer,
    pub queue: Vec<PendingStream>,
    pub serve_waker: Option<Waker>,
    pub take_waker: Option<Waker>,
    pub finished: bool,
    pub outstanding: usize,
}

impl State {
    pub fn new() -> Self {
        Self {
            stdout: CappedBuffer::new(STREAM_CAP_BYTES),
            stderr: CappedBuffer::new(STREAM_CAP_BYTES),
            queue: Vec::new(),
            serve_waker: None,
            take_waker: None,
            finished: false,
            outstanding: 0,
        }
    }
}
