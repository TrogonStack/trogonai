//! Derived identities. An `<Root>IdentityVersion` enum declares the UUIDv5 rule
//! of `<Root>Id` through `trogon.uuid.v1`, and the domain id gets a `derive`
//! that takes the domain value objects the template names.
//!
//! Every message that records the version must also record the id and every
//! input of the rule, so a reader can derive the id again. The receiving module
//! provides the value objects, the id's `unchecked(Uuid)` constructor and the
//! enum's Buffa module as `types`.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use buffa::ExtensionSet;
use buffa_codegen::idents::make_field_ident;
use buffa_descriptor::generated::{
    compiler::CodeGeneratorRequest,
    descriptor::{
        DescriptorProto, EnumDescriptorProto, EnumValueDescriptorProto, FieldDescriptorProto,
        field_descriptor_proto::{Label, Type},
    },
};
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};
use trogonai_base_proto::trogon::uuid::v1::{ENUM, ENUM_VALUE, Namespace, namespace::Value};
use uuid::Uuid;

use crate::{constants::IDENTITY_VERSION_SUFFIX, context::snake, schema::inputs};

pub(super) fn generate(request: &CodeGeneratorRequest) -> Result<TokenStream> {
    let mut messages = Vec::new();
    for file in inputs(request) {
        collect(&file.message_type, &mut messages);
    }
    let mut imports = BTreeSet::new();
    let mut derivations = TokenStream::new();
    for file in inputs(request) {
        let package = file.package.as_deref().context("missing package")?;
        for version in &file.enum_type {
            let name = version.name.as_deref().context("unnamed enum")?;
            let Some(root) = name
                .strip_suffix(IDENTITY_VERSION_SUFFIX)
                .filter(|root| !root.is_empty())
            else {
                continue;
            };
            let derivation = derivation(
                version,
                name,
                root,
                &format!(".{package}.{name}"),
                &messages,
                &mut imports,
            )
            .with_context(|| format!("generating {root}Id from {name}"))?;
            derivations.extend(derivation);
        }
    }
    ensure!(
        !derivations.is_empty(),
        "no <Root>{IDENTITY_VERSION_SUFFIX} enum selected"
    );
    let imports = imports.into_iter();
    Ok(quote! {
        use super::{#(#imports,)* types};
        use uuid::{Uuid, uuid};
        #derivations
    })
}

fn collect<'a>(messages: &'a [DescriptorProto], out: &mut Vec<&'a DescriptorProto>) {
    for message in messages {
        out.push(message);
        collect(&message.nested_type, out);
    }
}

fn derivation(
    version: &EnumDescriptorProto,
    name: &str,
    root: &str,
    fqn: &str,
    messages: &[&DescriptorProto],
    imports: &mut BTreeSet<Ident>,
) -> Result<TokenStream> {
    let mut values = version.value.iter().filter(|value| value.number != Some(0));
    let value = values.next().context("no version declared")?;
    ensure!(
        values.next().is_none(),
        "a second version needs a lookup of ids recorded under the first"
    );
    let value_name = value.name.as_deref().context("unnamed version")?;
    let namespace = Uuid::new_v5(&declared_namespace(version, value)?, value_name.as_bytes()).to_string();
    let template = value
        .options
        .extension(&ENUM_VALUE)
        .and_then(|options| options.format.into_option())
        .map(|format| format.template)
        .filter(|template| !template.is_empty())
        .with_context(|| format!("{value_name} declares no template"))?;
    let parts = parse(&template)?;

    let id_type = format!("{root}Id");
    let id_field = format!("{}_id", snake(root));
    let mut inputs = BTreeMap::new();
    let mut recorded = false;
    for message in messages {
        if !message
            .field
            .iter()
            .any(|field| field.type_name.as_deref() == Some(fqn))
        {
            continue;
        }
        recorded = true;
        let message_name = message.name.as_deref().unwrap_or_default();
        let id = value_object(message, &id_field)?;
        ensure!(
            id.name == id_type,
            "{message_name}.{id_field} is a {}, expected {id_type}",
            id.name
        );
        for part in &parts {
            let Part::Input(input) = part else { continue };
            let found = value_object(message, input)?;
            let known = inputs.entry(*input).or_insert(found);
            ensure!(
                *known == found,
                "{message_name}.{input} is a {}, elsewhere it is a {}",
                found.name,
                known.name
            );
        }
    }
    ensure!(recorded, "no selected message records {name}");

    let mut parameters = Vec::new();
    let mut declared = BTreeSet::new();
    let mut pieces = Vec::new();
    for part in &parts {
        match part {
            Part::Text(text) => pieces.push(quote!(#text)),
            Part::Input(input) => {
                let object = inputs[input];
                let field = make_field_ident(input);
                pieces.push(quote!(#field.as_str()));
                if declared.insert(input) {
                    let object_type = format_ident!("{}", object.name);
                    // Buffa enums map to `Copy` domain enums.
                    parameters.push(if object.is_enum {
                        quote!(#field: #object_type)
                    } else {
                        quote!(#field: &#object_type)
                    });
                    imports.insert(object_type);
                }
            }
        }
    }

    let id = format_ident!("{id_type}");
    let version_type = format_ident!("{name}");
    let version_value = format_ident!("{value_name}");
    imports.insert(id.clone());
    Ok(quote! {
        impl #id {
            /// The rule `derive` applies.
            pub const IDENTITY_VERSION: types::#version_type = types::#version_type::#version_value;

            pub fn derive(#(#parameters),*) -> Self {
                const NAMESPACE: Uuid = uuid!(#namespace);
                let name = [#(#pieces),*].concat();
                Self::unchecked(Uuid::new_v5(&NAMESPACE, name.as_bytes()))
            }
        }
    })
}

fn declared_namespace(version: &EnumDescriptorProto, value: &EnumValueDescriptorProto) -> Result<Uuid> {
    let own = value
        .options
        .extension(&ENUM_VALUE)
        .and_then(|options| options.format.into_option())
        .and_then(|format| format.namespace.into_option());
    let shared = version
        .options
        .extension(&ENUM)
        .and_then(|options| options.namespace.into_option());
    let Namespace { value, .. } = own.or(shared).context("no namespace declared")?;
    match value.context("the namespace is empty")? {
        Value::Uuid(raw) => Uuid::parse_str(&raw).with_context(|| format!("namespace {raw}")),
        Value::Dns(name) => Ok(Uuid::new_v5(&Uuid::NAMESPACE_DNS, name.as_bytes())),
        Value::Url(url) => Ok(Uuid::new_v5(&Uuid::NAMESPACE_URL, url.as_bytes())),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ValueObject<'a> {
    name: &'a str,
    is_enum: bool,
}

fn value_object<'a>(message: &'a DescriptorProto, field: &str) -> Result<ValueObject<'a>> {
    let owner = message.name.as_deref().unwrap_or_default();
    let descriptor: &FieldDescriptorProto = message
        .field
        .iter()
        .find(|candidate| candidate.name.as_deref() == Some(field))
        .with_context(|| format!("{owner} records the version but not {field}"))?;
    ensure!(
        descriptor.label != Some(Label::LABEL_REPEATED),
        "{owner}.{field} is repeated"
    );
    let is_enum = match descriptor.r#type {
        Some(Type::TYPE_MESSAGE) => false,
        Some(Type::TYPE_ENUM) => true,
        _ => bail!("{owner}.{field} is not a value object"),
    };
    let name = descriptor
        .type_name
        .as_deref()
        .and_then(|name| name.rsplit('.').next())
        .context("missing field type")?;
    Ok(ValueObject { name, is_enum })
}

enum Part<'a> {
    Text(&'a str),
    Input(&'a str),
}

fn parse(template: &str) -> Result<Vec<Part<'_>>> {
    let mut parts = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find(['{', '}']) {
        ensure!(
            rest[open..].starts_with('{'),
            "unmatched brace in template {template:?}"
        );
        if open > 0 {
            parts.push(Part::Text(&rest[..open]));
        }
        let (input, after) = rest[open + 1..]
            .split_once('}')
            .with_context(|| format!("unmatched brace in template {template:?}"))?;
        ensure!(
            !input.is_empty() && input.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "{input:?} is not a field name in template {template:?}"
        );
        ensure!(
            !(after.starts_with('{')),
            "inputs need a separator in template {template:?}"
        );
        parts.push(Part::Input(input));
        rest = after;
    }
    if !rest.is_empty() {
        parts.push(Part::Text(rest));
    }
    ensure!(
        parts.iter().any(|part| matches!(part, Part::Input(_))),
        "template {template:?} names no input"
    );
    Ok(parts)
}

#[cfg(test)]
mod tests;
