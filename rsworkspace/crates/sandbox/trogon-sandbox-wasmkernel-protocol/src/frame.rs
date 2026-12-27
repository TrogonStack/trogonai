use std::fmt;
use std::io::{self, Read, Write};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{FrameError, FramePrefix, PayloadCarrier};

/// One message and the raw bytes that belong to it.
///
/// On the wire it is a [`FramePrefix`], the message as JSON, then the payload. The payload stays out of the JSON so
/// file contents and output cost no encoding. A reader with its own I/O reads the prefix, then
/// [`FramePrefix::body_bytes`] more, and calls [`Frame::decode`].
#[derive(Clone, Eq, PartialEq)]
pub struct Frame<M> {
    message: M,
    payload: Vec<u8>,
}

impl<M> Frame<M> {
    pub fn message(&self) -> &M {
        &self.message
    }

    pub fn into_parts(self) -> (M, Vec<u8>) {
        (self.message, self.payload)
    }
}

impl<M: PayloadCarrier> Frame<M> {
    pub fn new(message: M, payload: Vec<u8>) -> Result<Self, FrameError> {
        if !payload.is_empty() && !message.carries_payload() {
            return Err(FrameError::UnexpectedPayload);
        }
        Ok(Self { message, payload })
    }
}

impl<M: PayloadCarrier + Serialize> Frame<M> {
    pub fn encode(&self) -> Result<Vec<u8>, FrameError> {
        let message = serde_json::to_vec(&self.message)?;
        let prefix = FramePrefix::new(message.len(), self.payload.len())?;
        let mut bytes = Vec::with_capacity(FramePrefix::BYTES + prefix.body_bytes());
        bytes.extend_from_slice(&prefix.encode());
        bytes.extend_from_slice(&message);
        bytes.extend_from_slice(&self.payload);
        Ok(bytes)
    }

    pub fn write_to(&self, writer: &mut impl Write) -> Result<(), FrameError> {
        writer.write_all(&self.encode()?)?;
        Ok(writer.flush()?)
    }
}

impl<M: PayloadCarrier + DeserializeOwned> Frame<M> {
    /// Decodes the bytes that followed `prefix`.
    pub fn decode(prefix: FramePrefix, mut body: Vec<u8>) -> Result<Self, FrameError> {
        if body.len() != prefix.body_bytes() {
            return Err(FrameError::CutShort);
        }
        let payload = body.split_off(prefix.message_bytes());
        Self::new(serde_json::from_slice(&body)?, payload)
    }

    /// The next frame, or `None` when the peer closed the stream between two frames.
    pub fn read_from(reader: &mut impl Read) -> Result<Option<Self>, FrameError> {
        let mut prefix = [0; FramePrefix::BYTES];
        let mut have = 0;
        while let Some(rest) = prefix.get_mut(have..).filter(|rest| !rest.is_empty()) {
            match reader.read(rest) {
                Ok(0) if have == 0 => return Ok(None),
                Ok(0) => return Err(FrameError::CutShort),
                Ok(n) => have += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        let prefix = FramePrefix::parse(prefix)?;
        let mut body = vec![0; prefix.body_bytes()];
        reader.read_exact(&mut body).map_err(|e| match e.kind() {
            io::ErrorKind::UnexpectedEof => FrameError::CutShort,
            _ => e.into(),
        })?;
        Self::decode(prefix, body).map(Some)
    }
}

impl<M: fmt::Debug> fmt::Debug for Frame<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("message", &self.message)
            .field("payload_bytes", &self.payload.len())
            .finish()
    }
}

#[cfg(test)]
mod tests;
