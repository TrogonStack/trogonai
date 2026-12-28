use buffa::Message;
use trogon_peer_service::PreparedPresentation;
use trogonai_proto::peers::v1alpha1::{PeerBatch, PreparedMessage};

use super::error::PeerVaultError;

pub(super) fn encode_presentation(record: &PreparedPresentation) -> Result<Vec<u8>, PeerVaultError> {
    let batch = record.batch().encode_to_vec();
    let messages: Vec<Vec<u8>> = record.messages().iter().map(Message::encode_to_vec).collect();
    let frame = record.frame().as_bytes();

    let mut out = Vec::new();
    push_bytes(&mut out, &batch)?;
    let count = u32::try_from(messages.len()).map_err(|_| PeerVaultError::Crypto)?;
    out.extend_from_slice(&count.to_be_bytes());
    for message in messages {
        push_bytes(&mut out, &message)?;
    }
    push_bytes(&mut out, frame)?;
    Ok(out)
}

pub(super) fn decode_presentation(bytes: &[u8]) -> Result<PreparedPresentation, PeerVaultError> {
    let mut cursor = 0usize;
    let batch_bytes = take_bytes(bytes, &mut cursor)?;
    let batch = PeerBatch::decode_from_slice(batch_bytes).map_err(|_| PeerVaultError::Crypto)?;
    let count = take_u32(bytes, &mut cursor)? as usize;
    if count > bytes.len() / 4 {
        return Err(PeerVaultError::Crypto);
    }
    let mut messages = Vec::new();
    for _ in 0..count {
        let message_bytes = take_bytes(bytes, &mut cursor)?;
        messages.push(PreparedMessage::decode_from_slice(message_bytes).map_err(|_| PeerVaultError::Crypto)?);
    }
    let frame_bytes = take_bytes(bytes, &mut cursor)?;
    if cursor != bytes.len() {
        return Err(PeerVaultError::Crypto);
    }
    let frame = std::str::from_utf8(frame_bytes)
        .map_err(|_| PeerVaultError::Crypto)?
        .to_owned();
    Ok(PreparedPresentation::from_port(batch, messages, frame))
}

fn push_bytes(out: &mut Vec<u8>, value: &[u8]) -> Result<(), PeerVaultError> {
    let len = u32::try_from(value.len()).map_err(|_| PeerVaultError::Crypto)?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(value);
    Ok(())
}

fn take_u32(bytes: &[u8], cursor: &mut usize) -> Result<u32, PeerVaultError> {
    let end = cursor.checked_add(4).ok_or(PeerVaultError::Crypto)?;
    let chunk = bytes.get(*cursor..end).ok_or(PeerVaultError::Crypto)?;
    *cursor = end;
    Ok(u32::from_be_bytes(
        chunk.try_into().map_err(|_| PeerVaultError::Crypto)?,
    ))
}

fn take_bytes<'a>(bytes: &'a [u8], cursor: &mut usize) -> Result<&'a [u8], PeerVaultError> {
    let len = take_u32(bytes, cursor)? as usize;
    let end = cursor.checked_add(len).ok_or(PeerVaultError::Crypto)?;
    let chunk = bytes.get(*cursor..end).ok_or(PeerVaultError::Crypto)?;
    *cursor = end;
    Ok(chunk)
}
