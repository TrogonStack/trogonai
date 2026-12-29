//! The plugin consumes only explicitly selected inputs. Buf sends source-retained
//! options separately from the runtime descriptors used by ordinary generators.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use buffa::ExtensionSet;
use buffa_codegen::{CodeGenConfig, context::CodeGenContext, idents::to_shouty_snake_case};
use buffa_descriptor::generated::{
    compiler::CodeGeneratorRequest,
    descriptor::{DescriptorProto, FileDescriptorProto, field_descriptor_proto::Type},
};
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};

use trogonai_proto::domain_codegen::options::{self, message_options::Model};

use crate::{
    enums,
    models::{self, Payload},
};

pub(super) struct Aggregate<'a> {
    pub package: &'a str,
    pub name: &'a str,
    pub envelope: Ident,
    pub slot: Ident,
    messages: BTreeMap<&'a str, &'a DescriptorProto>,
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

fn inputs(request: &CodeGeneratorRequest) -> impl Iterator<Item = &FileDescriptorProto> + Clone {
    request
        .proto_file
        .iter()
        .filter(|file| file.name.as_ref().is_some_and(|n| request.file_to_generate.contains(n)))
        .map(|file| {
            request
                .source_file_descriptors
                .iter()
                .find(|src| src.name == file.name)
                .unwrap_or(file)
        })
}

struct Selection<'a> {
    package: &'a str,
    payloads: Vec<(&'a DescriptorProto, Payload)>,
    values: BTreeMap<&'a str, &'a DescriptorProto>,
}

fn select(request: &CodeGeneratorRequest) -> Result<Selection<'_>> {
    let mut package = None;
    let mut payloads = Vec::new();
    let mut values = BTreeMap::new();
    for file in inputs(request) {
        for message in &file.message_type {
            let Some(role) = message.options.extension(&options::MESSAGE).and_then(|o| o.model) else {
                continue;
            };
            let name = message.name.as_deref().context("unnamed model")?;
            let local = file.package.as_deref().context("missing package")?;
            ensure!(
                *package.get_or_insert(local) == local,
                "model {name} outside aggregate package"
            );
            match role.as_known() {
                Some(Model::MODEL_COMMAND) => payloads.push((message, Payload::Command)),
                Some(Model::MODEL_EVENT) => payloads.push((message, Payload::Event)),
                Some(Model::MODEL_VALUE_OBJECT) => {
                    values.insert(name, message);
                }
                Some(Model::MODEL_UNSPECIFIED) => bail!("{name} has MODEL_UNSPECIFIED"),
                None => bail!("{name} has unknown model role {}", role.to_i32()),
            }
        }
    }
    Ok(Selection {
        package: package.context("no domain models selected")?,
        payloads,
        values,
    })
}

pub(super) fn generate(request: &CodeGeneratorRequest) -> Result<(TokenStream, TokenStream)> {
    let Selection {
        package,
        payloads,
        values,
    } = select(request)?;
    let mut out = Output::default();
    let messages = inputs(request)
        .filter(|f| f.package.as_deref() == Some(package))
        .flat_map(|f| &f.message_type)
        .filter_map(|m| Some((m.name.as_deref()?, m)))
        .collect::<BTreeMap<_, _>>();
    let mut envelopes = messages.iter().filter_map(|(name, message)| {
        let root = name.strip_suffix("Event").filter(|s| !s.is_empty())?;
        // A selected payload such as RecordEvent is never an envelope.
        message
            .options
            .extension(&options::MESSAGE)
            .and_then(|o| o.model)
            .is_none()
            .then_some((root, *message))
    });
    if let Some((root, envelope)) = envelopes.next() {
        ensure!(envelopes.next().is_none(), "multiple aggregate envelopes");
        let cases = event_cases(envelope)?;
        let slot = envelope.oneof_decl[0].name.as_deref().context("missing oneof name")?;
        let schema = Aggregate {
            package,
            name: root,
            envelope: format_ident!("{root}Event"),
            slot: buffa_codegen::idents::make_field_ident(slot),
            messages,
            values: &values,
        };
        for name in values.keys() {
            ensure!(
                !cases.contains(format!(".{package}.{name}").as_str()),
                "{name} is a value object in the event envelope"
            );
        }
        for (model, role) in payloads {
            let name = model.name.as_deref().context("unnamed model")?;
            let in_envelope = cases.contains(format!(".{package}.{name}").as_str());
            ensure!(
                in_envelope == (role == Payload::Event),
                "{name} declared as {role:?} disagrees with the event envelope"
            );
            models::emit(&schema, model, role, &mut out).with_context(|| format!("generating {name}"))?;
        }
    } else {
        ensure!(payloads.is_empty(), "expected an <Aggregate>Event envelope");
    }
    let config = CodeGenConfig::default();
    let context = CodeGenContext::for_generate(&request.proto_file, &request.file_to_generate, &config);
    for message in values.values() {
        enums::choice(message, package, &context, &mut out)?;
    }
    enums::validated(inputs(request), package, &mut out)?;
    let Output {
        model,
        adapters,
        imports,
        command_error,
        domain,
    } = out;
    let imports = (!imports.is_empty()).then(|| {
        let types = imports.into_iter();
        quote!(use super::{#(#types),*};)
    });
    Ok((
        quote! { #imports #model },
        quote! {
            use super::wire; #command_error
            use super::super::domain::{#domain generated::*};
            #adapters
        },
    ))
}

fn event_cases(envelope: &DescriptorProto) -> Result<BTreeSet<&str>> {
    ensure!(
        envelope.oneof_decl.len() == 1 && !envelope.field.is_empty(),
        "expected a single event oneof"
    );
    let mut cases = BTreeSet::new();
    for field in &envelope.field {
        ensure!(
            field.r#type == Some(Type::TYPE_MESSAGE) && field.oneof_index == Some(0),
            "expected a message in the event oneof"
        );
        let case = field.type_name.as_deref().context("missing event payload")?;
        ensure!(cases.insert(case), "ambiguous event case for {case}");
    }
    Ok(cases)
}
