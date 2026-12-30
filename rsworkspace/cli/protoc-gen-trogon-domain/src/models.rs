use anyhow::{Context, Result, ensure};
use buffa::ExtensionSet;
use buffa_codegen::idents::{make_field_ident, to_upper_camel_case};
use buffa_descriptor::generated::descriptor::{
    DescriptorProto, FieldDescriptorProto,
    feature_set::FieldPresence,
    field_descriptor_proto::{Label, Type},
};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use trogonai_proto::domain_codegen::options::{self, field_options::Placement};

use crate::context::{Aggregate, Output, snake};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Payload {
    Command,
    Event,
}

fn is_required(field: &FieldDescriptorProto) -> bool {
    field.label == Some(Label::LABEL_OPTIONAL)
        && field.oneof_index.is_none()
        && field.options.features.field_presence == Some(FieldPresence::LEGACY_REQUIRED)
}

#[derive(Default)]
struct Fields {
    declarations: TokenStream,
    locals: TokenStream,
    read: TokenStream,
    write: TokenStream,
}

impl Fields {
    fn nested(
        &mut self,
        schema: &Aggregate<'_>,
        field: &FieldDescriptorProto,
        role: Payload,
        out: &mut Output,
    ) -> Result<()> {
        let name = field.name.as_deref().context("unnamed field")?;
        ensure!(field.r#type == Some(Type::TYPE_MESSAGE), "unsupported field {name}");
        let fqn = field.type_name.as_deref().context("missing message type")?;
        let message = schema.message(fqn)?;
        let message_name = message.name.as_deref().context("unnamed message")?;
        let ty = format_ident!("{message_name}");
        let member = make_field_ident(name);
        let required = quote!(value.#member.as_option().ok_or(CommandWireError::MissingField(#name))?);
        if schema.values.contains_key(message_name) {
            self.declarations.extend(quote!(pub #member: #ty,));
            let invalid = format_ident!("Invalid{}", to_upper_camel_case(name));
            self.read
                .extend(quote!(#member: #ty::from_wire(#required).ok_or(CommandWireError::#invalid)?,));
            self.write
                .extend(quote!(#member: wire::#ty::from(value.#member).into(),));
            return Ok(());
        }
        let borrow = (role == Payload::Event).then(|| quote!(&'a));
        let value = if role == Payload::Event {
            quote!(value.#member)
        } else {
            quote!(&value.#member)
        };
        self.declarations.extend(quote!(pub #member: #borrow #ty,));
        out.imports.insert(ty);
        let decode = format_ident!("{name}_from_proto");
        let encode = format_ident!("{name}_to_proto");
        let mut extra = Vec::new();
        for child in &message.field {
            let Some(placement) = child.options.extension(&options::FIELD).and_then(|o| o.placement) else {
                continue;
            };
            let nested = child.name.as_deref().context("unnamed promoted field")?;
            ensure!(
                placement.as_known() == Some(Placement::PLACEMENT_PARENT),
                "invalid placement for {nested}"
            );
            ensure!(
                child.label == Some(Label::LABEL_OPTIONAL)
                    && child.oneof_index.is_none()
                    && child.r#type == Some(Type::TYPE_MESSAGE)
                    && !is_required(child),
                "{nested} must be an optional message"
            );
            let field = make_field_ident(nested);
            let ty = format_ident!("{}", to_upper_camel_case(nested));
            let read = format_ident!("{nested}_from_proto");
            out.imports.insert(ty.clone());
            self.declarations.extend(quote!(pub #field: Option<#borrow #ty>,));
            self.read.extend(quote!(#field: super::#read(#member)?,));
            extra.push(if role == Payload::Event {
                quote!(value.#field)
            } else {
                quote!(value.#field.as_ref())
            });
        }
        let arg = if extra.is_empty() {
            required
        } else {
            self.locals.extend(quote!(let #member = #required;));
            quote!(#member)
        };
        self.read.extend(quote!(#member: super::#decode(#arg)?,));
        self.write
            .extend(quote!(#member: super::#encode(#value, #(#extra),*)?.into(),));
        Ok(())
    }
}

pub(super) fn emit(schema: &Aggregate<'_>, input: &DescriptorProto, role: Payload, out: &mut Output) -> Result<()> {
    let name = input.name.as_deref().context("unnamed model")?;
    let ty = format_ident!("{name}");
    let identity = format!("{}_id", snake(schema.name));
    let id = make_field_ident(&identity);
    let id_ty = format_ident!("{}Id", schema.name);
    ensure!(
        input
            .field
            .iter()
            .any(|f| f.name.as_deref() == Some(&identity) && f.r#type == Some(Type::TYPE_STRING)),
        "expected a string {identity}"
    );
    out.imports.insert(id_ty.clone());

    let mut fields = Fields::default();
    for field in &input.field {
        let name = field.name.as_deref().context("unnamed field")?;
        ensure!(is_required(field), "{name} must be required and singular");
        if name != identity {
            fields.nested(schema, field, role, out)?;
        }
    }
    let Fields {
        declarations,
        locals,
        read,
        write,
    } = fields;
    let simple = input.field.len() == 1;
    let borrowed = role == Payload::Event && !simple;
    if !borrowed {
        out.domain = Some(quote!(self,));
    }
    let lifetime = borrowed.then(|| quote!(<'a>));
    let borrow = borrowed.then(|| quote!(&'a));
    let equality = simple.then(|| quote!(, PartialEq, Eq));
    out.model.extend(quote! {
        #[derive(Debug, Clone #equality)]
        pub struct #ty #lifetime { pub id: #borrow #id_ty, #declarations }
    });
    let values = quote!(#id: value.id.to_string(), #write);
    if role == Payload::Event {
        let envelope = &schema.envelope;
        let slot = &schema.slot;
        let wrapped = quote!(Self { #slot: Some(wire::#ty { #values }.into()) });
        if simple {
            let id_error = format_ident!("{}IdError", schema.name);
            out.adapters.extend(quote! {
                impl TryFrom<&wire::#ty> for #ty {
                    type Error = domain::#id_error;
                    fn try_from(value: &wire::#ty) -> Result<Self, Self::Error> {
                        Ok(Self { id: domain::#id_ty::from_recorded(&value.#id)? })
                    }
                }
                impl From<#ty> for wire::#envelope {
                    fn from(value: #ty) -> Self { #wrapped }
                }
            });
        } else {
            out.adapters.extend(quote! {
                impl TryFrom<#ty<'_>> for wire::#envelope {
                    type Error = super::EncodeError;
                    fn try_from(value: #ty<'_>) -> Result<Self,Self::Error> { Ok(#wrapped) }
                }
            });
        }
        return Ok(());
    }

    out.command_error = Some(quote!(
        use super::CommandWireError;
    ));
    out.adapters.extend(quote! {
        impl TryFrom<wire::#ty> for #ty {
            type Error = CommandWireError;
            fn try_from(value: wire::#ty) -> Result<Self,Self::Error> {
                if value.#id.is_empty() { return Err(CommandWireError::MissingField(#identity)); }
                #locals
                Ok(Self { id: domain::#id_ty::parse(&value.#id)?, #read })
            }
        }
    });
    if simple {
        out.model.extend(quote! {
            impl #ty {
                pub fn new(id: #id_ty) -> Self { Self { id } }
            }
        });
        out.adapters.extend(quote! {
            impl From<&#ty> for wire::#ty {
                fn from(value: &#ty) -> Self { Self { #values } }
            }
        });
    } else {
        out.adapters.extend(quote! {
            impl TryFrom<&#ty> for wire::#ty {
                type Error = super::EncodeError;
                fn try_from(value: &#ty) -> Result<Self,Self::Error> { Ok(Self { #values }) }
            }
        });
    }
    Ok(())
}
