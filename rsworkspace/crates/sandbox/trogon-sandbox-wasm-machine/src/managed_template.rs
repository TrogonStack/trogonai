//! An operator-pinned kernel checkpoint. Only a pristine boot can produce this
//! format. A console checkpoint may already contain an actor or a TLS session.
use std::num::NonZeroU32;
use std::path::Path;

use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::{
    ArtifactError, BootEntropy, ColdBoot, Initrd, Machine, MachineAssets, MachineError, managed_darwin_boot_args_now,
    read_limited,
};

const MAGIC: &[u8; 8] = b"TRGTPL01";

pub struct ManagedTemplate {
    memory_mib: NonZeroU32,
    kernel: Vec<u8>,
    initrd: Vec<u8>,
    arguments: String,
    identity: [u8; 32],
    assets: MachineAssets,
}

impl ManagedTemplate {
    pub fn load(
        assets: MachineAssets,
        kernel: &Path,
        initrd: &Path,
        memory_mib: NonZeroU32,
        arguments: &str,
    ) -> Result<Self, ArtifactError> {
        if memory_mib.get() > 2048 || !arguments.split_ascii_whitespace().any(|word| word == "-trgclone") {
            return Err(ArtifactError::Configuration);
        }
        let kernel = read_limited(kernel, 256 << 20)?;
        let initrd = read_limited(initrd, 512 << 20)?;
        // Bind the exact input bytes used below. Only the host's dynamic UTC is excluded.
        let identity = Sha256::new()
            .chain_update(MAGIC)
            .chain_update(assets.runtime.digest)
            .chain_update(assets.disk.digest())
            .chain_update(memory_mib.get().to_le_bytes())
            .chain_update(Sha256::digest(&kernel))
            .chain_update(Sha256::digest(&initrd))
            .chain_update(arguments.as_bytes())
            .finalize()
            .into();
        Ok(Self {
            assets,
            memory_mib,
            kernel,
            initrd,
            arguments: managed_darwin_boot_args_now(arguments)?,
            identity,
        })
    }

    pub fn prepare(self) -> Result<Zeroizing<Vec<u8>>, MachineError> {
        let machine = self.assets.runtime.cold_boot(
            self.assets.disk,
            ColdBoot {
                memory_mib: self.memory_mib,
                kernel: &self.kernel,
                initrd: if self.initrd.starts_with(&[0x1f, 0x8b]) {
                    Initrd::Gzip(&self.initrd)
                } else {
                    Initrd::Raw(&self.initrd)
                },
                entropy: BootEntropy::DarwinXnuRandomSeed,
                arguments: &self.arguments,
            },
        )?;
        let mut template = Zeroizing::new(Vec::from(*MAGIC));
        template.extend_from_slice(&self.identity);
        machine.prepare_template(&mut template)?;
        Ok(template)
    }

    pub fn restore(self, path: &Path, expected_sha256: &str) -> Result<Machine, ArtifactError> {
        let template = Zeroizing::new(crate::artifact_io::read_private(
            path,
            u64::from(self.memory_mib.get()) * (1 << 20) + (256 << 20),
        )?);
        let state = verified_state(&template, &self.identity, expected_sha256)?;
        Ok(self.assets.runtime.restore_boot_snapshot(self.assets.disk, state)?)
    }
}

fn verified_state<'a>(
    template: &'a [u8],
    identity: &[u8; 32],
    expected_sha256: &str,
) -> Result<&'a [u8], MachineError> {
    if hex::encode(Sha256::digest(template)) != expected_sha256 {
        return Err(MachineError::CheckpointIntegrity);
    }
    let state = template
        .strip_prefix(MAGIC)
        .and_then(|bytes| bytes.strip_prefix(identity))
        .ok_or(MachineError::CheckpointIdentity)?;
    if !state.starts_with(b"TRGARM26") {
        return Err(MachineError::CheckpointFormat);
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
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
}
