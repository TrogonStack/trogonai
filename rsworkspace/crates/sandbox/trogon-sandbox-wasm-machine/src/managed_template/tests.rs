use super::*;

#[test]
fn managed_template_requires_external_pin_boot_identity_and_reseedable_state() -> Result<(), MachineError> {
    let id = [5; 32];
    let mut bytes = [MAGIC.as_slice(), &id, b"TRGARM26example"].concat();
    let pin = hex::encode(Sha256::digest(&bytes));
    assert_eq!(verified_state(&bytes, &id, &pin)?, b"TRGARM26example");
    assert!(verified_state(&bytes, &[4; 32], &pin).is_err());
    bytes.push(1);
    assert!(verified_state(&bytes, &id, &pin).is_err());
    for input in [
        b"TRGVM001".as_slice(),
        b"",
        &[MAGIC.as_slice(), &id, b"TRGARM25"].concat(),
    ] {
        assert!(verified_state(input, &id, &hex::encode(Sha256::digest(input))).is_err());
    }
    Ok(())
}
