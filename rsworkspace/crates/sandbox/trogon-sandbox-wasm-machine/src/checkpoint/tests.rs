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
