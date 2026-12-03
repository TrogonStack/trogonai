use crate::MachineError;
use sha2::{Digest as _, Sha256};

const MAGIC: &[u8; 8] = b"TRGVM001";
pub(crate) const HEADER: usize = MAGIC.len() + 3 * 32;

pub(crate) fn encode(runtime: &[u8; 32], disk: &[u8; 32], state: &[u8]) -> Vec<u8> {
    encode_with_magic(MAGIC, runtime, disk, state)
}

pub(crate) fn encode_disk(runtime: &[u8; 32], disk: &[u8; 32], state: &[u8]) -> Vec<u8> {
    encode_with_magic(b"TRGVD001", runtime, disk, state)
}

fn encode_with_magic(magic: &[u8; 8], runtime: &[u8; 32], disk: &[u8; 32], state: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(HEADER + state.len());
    output.extend_from_slice(magic);
    output.extend_from_slice(runtime);
    output.extend_from_slice(disk);
    output.extend_from_slice(&Sha256::digest(state));
    output.extend_from_slice(state);
    output
}

pub(crate) fn decode<'a>(input: &'a [u8], runtime: &[u8; 32], disk: &[u8; 32]) -> Result<&'a [u8], MachineError> {
    decode_with_magic(MAGIC, input, runtime, disk)
}

pub(crate) fn decode_disk<'a>(input: &'a [u8], runtime: &[u8; 32], disk: &[u8; 32]) -> Result<&'a [u8], MachineError> {
    decode_with_magic(b"TRGVD001", input, runtime, disk)
}

fn decode_with_magic<'a>(
    magic: &[u8; 8],
    input: &'a [u8],
    runtime: &[u8; 32],
    disk: &[u8; 32],
) -> Result<&'a [u8], MachineError> {
    if input.len() <= HEADER || !input.starts_with(magic) {
        return Err(MachineError::CheckpointFormat);
    }
    if input[8..40] != runtime[..] || input[40..72] != disk[..] {
        return Err(MachineError::CheckpointIdentity);
    }
    let state = &input[HEADER..];
    if input[72..HEADER] != Sha256::digest(state)[..] {
        return Err(MachineError::CheckpointIntegrity);
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_envelope_is_separate_and_binds_runtime_disk_and_payload() -> Result<(), MachineError> {
        let encoded = encode_disk(&[1; 32], &[2; 32], b"TRGDSK01payload");
        assert_eq!(decode_disk(&encoded, &[1; 32], &[2; 32])?, b"TRGDSK01payload");
        assert!(matches!(
            decode(&encoded, &[1; 32], &[2; 32]),
            Err(MachineError::CheckpointFormat)
        ));
        assert!(matches!(
            decode_disk(&encoded, &[3; 32], &[2; 32]),
            Err(MachineError::CheckpointIdentity)
        ));
        assert!(matches!(
            decode_disk(&encoded, &[1; 32], &[3; 32]),
            Err(MachineError::CheckpointIdentity)
        ));
        let mut corrupt = encoded;
        *corrupt.last_mut().ok_or(MachineError::CheckpointFormat)? ^= 1;
        assert!(matches!(
            decode_disk(&corrupt, &[1; 32], &[2; 32]),
            Err(MachineError::CheckpointIntegrity)
        ));
        let full = encode(&[1; 32], &[2; 32], b"full-state");
        assert!(matches!(
            decode_disk(&full, &[1; 32], &[2; 32]),
            Err(MachineError::CheckpointFormat)
        ));
        assert_eq!(decode(&full, &[1; 32], &[2; 32])?, b"full-state");
        Ok(())
    }
}
