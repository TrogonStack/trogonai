use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use buffa_codegen::idents::to_shouty_snake_case;
use buffa_descriptor::generated::descriptor::DescriptorProto;
use proc_macro2::{Ident, TokenStream};

pub(super) struct Aggregate<'a> {
    pub package: &'a str,
    pub name: &'a str,
    pub envelope: Ident,
    pub slot: Ident,
    pub messages: BTreeMap<&'a str, &'a DescriptorProto>,
    pub values: &'a BTreeMap<&'a str, &'a DescriptorProto>,
}

impl<'a> Aggregate<'a> {
    pub fn message(&self, fqn: &str) -> Result<&'a DescriptorProto> {
        let local = fqn
            .strip_prefix(&format!(".{}.", self.package))
            .context("expected a local message")?;
        self.messages
            .get(local)
            .copied()
            .with_context(|| format!("missing {fqn}"))
    }
}

pub(super) fn snake(name: &str) -> String {
    to_shouty_snake_case(name).to_ascii_lowercase()
}

#[derive(Default)]
pub(super) struct Output {
    pub model: TokenStream,
    pub adapters: TokenStream,
    pub imports: BTreeSet<Ident>,
    pub command_error: Option<TokenStream>,
    pub domain: Option<TokenStream>,
}
