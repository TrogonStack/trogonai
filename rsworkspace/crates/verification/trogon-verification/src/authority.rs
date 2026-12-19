//! The transport supplies the principal. Request bodies carry no identity or role assertions.
use anyhow::{Context as _, Result, ensure};
use prost::Message;
use sha2::{Digest, Sha256};

use crate::{
    lifecycle, proof, valid_token,
    wire::{Command, command::Action},
};

#[derive(Debug, Clone, Copy)]
pub struct Principal<'a> {
    pub project: &'a str,
    pub actor: &'a str,
    pub role: &'a str,
}

pub fn owner(action: &Action) -> Result<(&'static str, &'static str)> {
    Ok(match action {
        Action::RegisterProject(_) | Action::ReplacePolicy(_) | Action::WithdrawEvidence(_) => ("project", "owner"),
        Action::Proof(command) => proof::owner(command.action.as_ref().context("missing proof command")?),
        Action::Lifecycle(command) => lifecycle::owner(command.action.as_ref().context("missing lifecycle command")?),
        Action::BeginDelivery(_) => ("delivery", "dispatcher"),
        Action::FlagDeliveryUncertainty(_) | Action::AuthorizeRedelivery(_) | Action::SettleDelivery(_) => {
            ("delivery", "reconciler")
        }
        Action::AuthorizeRoute(_) => ("route", "publisher"),
        Action::RetireObject(_) => ("object", "retention-processor"),
    })
}

impl Principal<'_> {
    pub(crate) fn admit(&self, command: &Command) -> Result<Vec<u8>> {
        let action = command.action.as_ref().context("missing command")?;
        let (kind, role) = owner(action)?;
        ensure!(
            self.project == command.project && self.role == role && valid_token(self.actor),
            "forbidden"
        );
        ensure!(
            command.kind == kind && (kind != "project" || command.key == "scope"),
            "wrong stream"
        );
        ensure!(
            [
                &command.project,
                &command.id,
                &command.key,
                &command.correlation,
                &command.cause
            ]
            .iter()
            .all(|v| valid_token(v)),
            "invalid command identity"
        );
        ensure!(
            command.encoded_len() <= 128 * 1024 && command.pins.len() <= 32,
            "command too large"
        );
        let mut digest = Sha256::new();
        digest.update(b"verification.command.v1\0");
        for input in [self.actor.as_bytes(), self.role.as_bytes(), &command.encode_to_vec()] {
            digest.update((input.len() as u64).to_be_bytes());
            digest.update(input);
        }
        Ok(digest.finalize().to_vec())
    }
}
