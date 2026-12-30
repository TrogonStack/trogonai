use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use buffa::ExtensionSet;
use buffa_codegen::{
    context::CodeGenContext,
    idents::{make_field_ident, rust_path_to_tokens, to_shouty_snake_case, to_upper_camel_case},
};
use buffa_descriptor::generated::descriptor::{
    DescriptorProto, EnumDescriptorProto, FileDescriptorProto,
    field_descriptor_proto::{Label, Type},
};
use quote::{format_ident, quote};
use trogonai_proto::domain_codegen::validate;

use crate::context::{Output, snake};

/// A oneof of empty messages has the same information as a Rust enum.
pub(super) fn choice(
    message: &DescriptorProto,
    package: &str,
    context: &CodeGenContext<'_>,
    out: &mut Output,
) -> Result<()> {
    let name = message.name.as_deref().context("unnamed choice")?;
    let ty = format_ident!("{name}");
    let module = make_field_ident(&context.nested_module_name(package, name));
    let [choice] = message.oneof_decl.as_slice() else {
        anyhow::bail!("{name} needs one oneof of empty messages for MODEL_VALUE_OBJECT");
    };
    ensure!(!message.field.is_empty(), "{name} has no value object variants");
    let oneof = choice.name.as_deref().context("unnamed oneof")?;
    let slot = make_field_ident(oneof);
    let kind = format_ident!("{}", to_upper_camel_case(oneof));
    let mut variants = Vec::new();
    let mut payloads = Vec::new();
    for field in &message.field {
        let variant = to_upper_camel_case(field.name.as_deref().context("unnamed variant")?);
        let fqn = format!(".{package}.{name}.{variant}");
        ensure!(
            field.r#type == Some(Type::TYPE_MESSAGE)
                && field.oneof_index == Some(0)
                && field.type_name.as_deref() == Some(&fqn)
                && message
                    .nested_type
                    .iter()
                    .any(|m| m.name.as_deref() == Some(&variant) && m.field.is_empty()),
            "{name}.{variant} needs a payload mapping"
        );
        let path = context
            .rust_type_relative(&fqn, package, 0)
            .context("unresolved variant type")?;
        payloads.push(rust_path_to_tokens(&path));
        variants.push(format_ident!("{variant}"));
    }
    out.model.extend(quote! {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum #ty { #(#variants,)* }
    });
    out.adapters.extend(quote! {
        impl From<#ty> for wire::#ty {
            fn from(value: #ty) -> Self {
                let case = match value { #(#ty::#variants => wire::#payloads {}.into(),)* };
                Self { #slot: Some(case) }
            }
        }
        impl #ty {
            pub(in crate::commands) fn from_wire(value: &wire::#ty) -> Option<Self> {
                match value.#slot.as_ref()? {
                    #(wire::#module::#kind::#variants(_) => Some(Self::#variants),)*
                }
            }
        }
    });
    Ok(())
}

/// A field can narrow a protobuf enum. Only share the generated type across
/// fields if they agree on the allowed values.
pub(super) fn validated<'a>(
    files: impl Iterator<Item = &'a FileDescriptorProto> + Clone,
    aggregate_package: &str,
    out: &mut Output,
) -> Result<()> {
    let mut projections = BTreeMap::new();
    for field in files.clone().flat_map(|f| &f.message_type).flat_map(|m| &m.field) {
        if field.r#type != Some(Type::TYPE_ENUM) || field.label != Some(Label::LABEL_OPTIONAL) {
            continue;
        }
        let Some(rules) = field.options.extension(&validate::FIELD) else {
            continue;
        };
        let Some(validate::field_rules::Type::Enum(values)) = rules.r#type else {
            continue;
        };
        if rules.required != Some(true)
            || values.defined_only != Some(true)
            || rules.ignore == Some(validate::Ignore::IGNORE_ALWAYS)
        {
            continue;
        }
        let fqn = field.type_name.as_deref().context("missing enum type")?;
        let (package, name) = fqn
            .trim_start_matches('.')
            .rsplit_once('.')
            .context("expected a qualified enum")?;
        let ty = files
            .clone()
            .filter(|f| f.package.as_deref() == Some(package))
            .flat_map(|f| &f.enum_type)
            .find(|e| e.name.as_deref() == Some(name))
            .with_context(|| format!("missing selected enum {fqn}"))?;
        ensure!(
            rules.cel.is_empty()
                && rules.cel_expression.is_empty()
                && rules.ignore.unwrap_or_default() == validate::Ignore::IGNORE_UNSPECIFIED,
            "unsupported constraints for {fqn}"
        );
        let selected = ty
            .value
            .iter()
            .map(|v| {
                let n = v.number.context("missing enum number")?;
                Ok(values.r#const.is_none_or(|c| c == n)
                    && (values.r#in.is_empty() || values.r#in.contains(&n))
                    && !values.not_in.contains(&n))
            })
            .collect::<Result<Vec<_>>>()?;
        if let Some((previous, allowed)) = projections.insert(name, (package, selected.clone())) {
            ensure!(
                previous == package && allowed == selected,
                "conflicting field constraints for {fqn}"
            );
            continue;
        }
        let module = if package == aggregate_package {
            quote!(wire)
        } else {
            quote!(super::state_wire)
        };
        constrained_enum(ty, &selected, module, out)?;
    }
    Ok(())
}

fn constrained_enum(
    descriptor: &EnumDescriptorProto,
    selected: &[bool],
    module: proc_macro2::TokenStream,
    out: &mut Output,
) -> Result<()> {
    let name = descriptor.name.as_deref().context("unnamed enum")?;
    let ty = format_ident!("{name}");
    let error = format_ident!("{name}Error");
    let label = snake(name).replace('_', " ");
    let missing = format!("{label} is missing");
    let unknown = format!("unknown {label}: {{0}}");
    let prefix = format!("{}_", to_shouty_snake_case(name));
    let mut variants = Vec::new();
    let mut wire = Vec::new();
    for (value, allowed) in descriptor.value.iter().zip(selected) {
        if !allowed {
            continue;
        }
        let name = value.name.as_deref().context("unnamed variant")?;
        let suffix = name.strip_prefix(&prefix).context("unexpected enum value prefix")?;
        variants.push(format_ident!("{}", to_upper_camel_case(suffix)));
        wire.push(format_ident!("{name}"));
    }
    ensure!(!variants.is_empty(), "no allowed values for {name}");
    out.model.extend(quote! {
        #[derive(Debug,Clone,Copy,PartialEq,Eq)]
        pub(in crate::commands) enum #ty { #(#variants,)* }
        #[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
        pub enum #error {
            #[error(#missing)]
            Missing,
            #[error(#unknown)]
            Unknown(i32),
        }
    });
    out.adapters.extend(quote! {
        impl #ty {
            pub(in crate::commands) fn from_wire(value: Option<buffa::EnumValue<#module::#ty>>) -> Result<Self,#error> {
                let value = value.ok_or(#error::Missing)?;
                match value.as_known() {
                    #(Some(#module::#ty::#wire) => Ok(Self::#variants),)*
                    _ => Err(#error::Unknown(value.to_i32())),
                }
            }
        }
        impl From<#ty> for #module::#ty {
            fn from(value: #ty) -> Self {
                match value { #(#ty::#variants => Self::#wire,)* }
            }
        }
    });
    Ok(())
}
