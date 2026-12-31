//! Proc macros for exporting Trogon deciders as WASM components.

extern crate proc_macro;

use proc_macro::TokenStream;
use quote::quote;
use syn::{Token, parse_macro_input, punctuated::Punctuated};

/// Export one or more [`Decider`](trogon_decider::Decider) implementations as a WASM component.
#[proc_macro]
pub fn export_decider(input: TokenStream) -> TokenStream {
    let commands = parse_macro_input!(input with Punctuated<CommandSpec, Token![,]>::parse_terminated);
    if commands.is_empty() {
        return syn::Error::new(
            proc_macro2::Span::call_site(),
            "export_decider! requires at least one command",
        )
        .to_compile_error()
        .into();
    }

    // `trogon_decider_wit::WIT_DIR` is this crate's own dependency on `trogon-decider-wit`,
    // resolved (and baked into a `&'static str`) when *this* proc-macro crate was compiled.
    // Reading it here, rather than emitting `env!("CARGO_MANIFEST_DIR")` into the generated
    // tokens, keeps `wit_bindgen::generate!`'s `path:` independent of the directory depth of
    // whichever crate calls `export_decider!`. Bazel supplies a package-relative path, so make
    // it absolute from this compile action's working directory before handing it to wit-bindgen.
    let configured_wit_dir = std::path::PathBuf::from(trogon_decider_wit::WIT_DIR);
    let wit_dir = if configured_wit_dir.is_absolute() {
        configured_wit_dir
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(configured_wit_dir),
            Err(error) => {
                return syn::Error::new(
                    proc_macro2::Span::call_site(),
                    format!("export_decider!: cannot resolve WIT contract directory: {error}"),
                )
                .to_compile_error()
                .into();
            }
        }
    };
    if !wit_dir.is_dir() {
        return syn::Error::new(
            proc_macro2::Span::call_site(),
            format!(
                "export_decider!: WIT contract directory not found at '{}' \
                 (resolved from trogon_decider_wit::WIT_DIR); this points at the \
                 trogon-decider-wit crate that trogon-decider-guest-macros itself \
                 depends on, so a missing directory means that crate's checkout is \
                 incomplete or its `wit/` directory was moved",
                wit_dir.display(),
            ),
        )
        .to_compile_error()
        .into();
    }
    let wit_dir = wit_dir.to_string_lossy();

    let canonical = &commands[0];
    let canonical_ty = &canonical.ty;
    let module_name = &canonical.module;
    let module_version = &canonical.version;
    let state_schema_version = &canonical.state_schema_version;

    // Only the canonical command's `module`/`version` feed `descriptor()`, so a
    // bundle must agree on the exported module identity. These are string
    // literals, so reject any divergence at macro-expansion time (the
    // `state_schema_version` guard below covers its non-literal expression form).
    for command in commands.iter().skip(1) {
        if command.module.value() != canonical.module.value() {
            return syn::Error::new_spanned(
                &command.module,
                "all export_decider! commands must declare the same module",
            )
            .to_compile_error()
            .into();
        }
        if command.version.value() != canonical.version.value() {
            return syn::Error::new_spanned(
                &command.version,
                "all export_decider! commands must declare the same version",
            )
            .to_compile_error()
            .into();
        }
    }

    let stream_id_arms = commands.iter().map(|command| {
        let ty = &command.ty;
        let type_url = &command.type_url;
        let proto = &command.proto;
        let stream_id = quote! { <#ty as ::trogon_decider::Decider>::stream_id(&command) };
        let stream_id = match &command.stream_id {
            Some(render) => quote! { (#render)(#stream_id) },
            None => quote! { #stream_id.to_string() },
        };
        quote! {
            #type_url => {
                let command = ::trogon_decider_guest_sdk::decode_command::<
                    __trogon_decider_bindings::CommandEnvelope,
                    #proto,
                    #ty,
                    __trogon_decider_bindings::CommandDiagnostic,
                >(#type_url, envelope)?;
                Ok(#stream_id)
            }
        }
    });

    let decide_arms = commands.iter().map(|command| {
        let ty = &command.ty;
        let type_url = &command.type_url;
        let proto = &command.proto;
        quote! {
            #type_url => {
                let command = ::trogon_decider_guest_sdk::decode_command::<
                    __trogon_decider_bindings::CommandEnvelope,
                    #proto,
                    #ty,
                    __trogon_decider_bindings::CommandDiagnostic,
                >(#type_url, envelope)
                .map_err(__trogon_decider_bindings::DecideError::Faulted)?;
                let state = __trogon_decider_bindings::take_state(&self.state).map_err(|diagnostic| {
                    __trogon_decider_bindings::DecideError::Faulted(__trogon_decider_bindings::CommandDiagnostic {
                        code: "invalid-session".to_string(),
                        diagnostic,
                    })
                })?;
                ::trogon_decider_guest_sdk::decide_command::<
                    #ty,
                    __trogon_decider_bindings::DecideError,
                    __trogon_decider_bindings::AnyEnvelope,
                >(&command, state)
            }
        }
    });

    let command_specs = commands.iter().map(|command| {
        let type_url = &command.type_url;
        let ty = &command.ty;
        quote! {
            __trogon_decider_bindings::CommandSpec {
                command_type: (#type_url).to_string(),
                write_precondition: __trogon_decider_bindings::map_write_precondition_tag(
                    ::trogon_decider_guest_sdk::map_write_precondition(
                        <#ty as ::trogon_decider::Decider>::WRITE_PRECONDITION,
                    ),
                ),
                snapshot_policy: __trogon_decider_bindings::map_snapshot_policy_tag(
                    ::trogon_decider_guest_sdk::map_snapshot_cadence(
                        <#ty as ::trogon_decider::Decider>::SNAPSHOT_CADENCE,
                    ),
                ),
            }
        }
    });

    let bundle_bounds = if commands.len() == 1 {
        quote! {}
    } else {
        let bounds = commands.iter().skip(1).map(|command| {
            let ty = &command.ty;
            quote! {
                #ty: ::trogon_decider::Decider<
                    State = <#canonical_ty as ::trogon_decider::Decider>::State,
                    Event = <#canonical_ty as ::trogon_decider::Decider>::Event,
                >,
            }
        });
        quote! { where #(#bounds)* }
    };

    // Enforce the shared State/Event bundle constraint independently of the
    // wit-bindgen output. The `bundle_bounds` above live on the generated
    // `GuestSession` impl, so a wit-bindgen failure (e.g. an unresolved WIT path
    // under trybuild) hides the mismatch. This standalone assertion surfaces it
    // regardless, keeping the compile-fail guard meaningful.
    let bundle_assert = if commands.len() == 1 {
        quote! {}
    } else {
        let checks = commands.iter().skip(1).map(|command| {
            let ty = &command.ty;
            quote! {
                __assert_bundle_shares_state_event::<#canonical_ty, #ty>();
            }
        });
        quote! {
            const _: fn() = || {
                fn __assert_bundle_shares_state_event<Base, Bundled>()
                where
                    Base: ::trogon_decider::Decider,
                    Bundled: ::trogon_decider::Decider<
                        State = <Base as ::trogon_decider::Decider>::State,
                        Event = <Base as ::trogon_decider::Decider>::Event,
                    >,
                {
                }
                #(#checks)*
            };
        }
    };

    // Snapshot load/encode is wired only from the canonical command's
    // `state_schema_version`. Because the bundle shares one `State`, every command
    // must declare the same schema version; a divergent literal would otherwise be
    // silently ignored. Assert equality at compile time, mirroring the shared
    // State/Event guard above.
    let schema_assert = if commands.len() == 1 {
        quote! {}
    } else {
        let checks = commands.iter().skip(1).map(|command| {
            let schema = &command.state_schema_version;
            quote! {
                assert!(
                    __assert_bundle_shares_schema_version(#schema, #state_schema_version),
                    "all export_decider! commands must declare the same state_schema_version",
                );
            }
        });
        quote! {
            const _: () = {
                const fn __assert_bundle_shares_schema_version(a: &str, b: &str) -> bool {
                    let (a, b) = (a.as_bytes(), b.as_bytes());
                    if a.len() != b.len() {
                        return false;
                    }
                    let mut index = 0;
                    while index < a.len() {
                        if a[index] != b[index] {
                            return false;
                        }
                        index += 1;
                    }
                    true
                }
                #(#checks)*
            };
        }
    };

    let expanded = quote! {
        #bundle_assert

        #schema_assert

        #[doc(hidden)]
        mod __trogon_decider_bindings {
            wit_bindgen::generate!({
                world: "decider",
                path: #wit_dir,
                generate_all,
            });

            use ::trogon_decider_guest_sdk as sdk;
            use ::trogon_decider_guest_sdk::{
                AnyEnvelopeParts, AnyEnvelopeView, CommandEnvelopeView, DecideErrorView, CommandDiagnosticParts,
                SnapshotPolicyTag, WritePreconditionTag,
            };
            pub use exports::trogon::decider::handler::{
                AnyEnvelope, CommandEnvelope, CommandDiagnostic, CommandSpec, DecideError, ErrorDetails,
                EvolveError, Guest, GuestSession, ModuleDescriptor, SnapshotPolicy, SnapshotRestoreError,
                WritePrecondition,
            };

            pub(super) fn take_state<S>(state: &::core::cell::RefCell<Option<S>>) -> Result<S, ErrorDetails> {
                state.take().ok_or_else(|| ErrorDetails {
                    message: "cannot reuse a failed session".to_string(),
                    details: Vec::new(),
                })
            }

            pub(super) fn unknown_command(actual: &str) -> CommandDiagnostic {
                CommandDiagnosticParts::from(sdk::CommandBridgeError::UnknownCommandType {
                    actual: actual.to_owned(),
                }).into()
            }

            impl From<sdk::ErrorDetails> for ErrorDetails {
                fn from(value: sdk::ErrorDetails) -> Self {
                    Self { message: value.message, details: value.details }
                }
            }

            impl<E: ::std::error::Error + 'static> From<sdk::SnapshotRestoreError<E>> for SnapshotRestoreError {
                fn from(error: sdk::SnapshotRestoreError<E>) -> Self {
                    let diagnostic = error.diagnostic().into();
                    match error {
                        sdk::SnapshotRestoreError::DecodeFailed(_) => Self::DecodeFailed(diagnostic),
                        sdk::SnapshotRestoreError::InvalidState(_) => Self::InvalidState(diagnostic),
                    }
                }
            }

            impl From<sdk::ReplayError> for EvolveError {
                fn from(error: sdk::ReplayError) -> Self {
                    let diagnostic = error.diagnostic().into();
                    match error {
                        sdk::ReplayError::DecodeFailed(_) => Self::DecodeFailed(diagnostic),
                        sdk::ReplayError::InvalidTransition(_) => Self::InvalidTransition(diagnostic),
                    }
                }
            }

            impl From<CommandDiagnosticParts> for CommandDiagnostic {
                fn from(value: CommandDiagnosticParts) -> Self {
                    Self {
                        code: value.code,
                        diagnostic: value.diagnostic.into(),
                    }
                }
            }

            impl DecideErrorView for DecideError {
                fn rejected(parts: CommandDiagnosticParts) -> Self {
                    Self::Rejected(parts.into())
                }

                fn faulted(parts: CommandDiagnosticParts) -> Self {
                    Self::Faulted(parts.into())
                }
            }

            impl CommandEnvelopeView for CommandEnvelope {
                fn command_type(&self) -> &str {
                    self.type_.as_str()
                }

                fn command_payload(&self) -> &[u8] {
                    &self.payload
                }
            }

            impl AnyEnvelopeView for AnyEnvelope {
                fn event_type(&self) -> &str {
                    self.type_.as_str()
                }

                fn event_payload(&self) -> &[u8] {
                    &self.payload
                }
            }

            impl From<AnyEnvelopeParts> for AnyEnvelope {
                fn from(value: AnyEnvelopeParts) -> Self {
                    Self {
                        type_: value.type_url,
                        payload: value.payload,
                    }
                }
            }

            pub fn map_write_precondition_tag(tag: WritePreconditionTag) -> WritePrecondition {
                match tag {
                    WritePreconditionTag::StreamUnchanged => WritePrecondition::StreamUnchanged,
                    WritePreconditionTag::NoStream => WritePrecondition::NoStream,
                    WritePreconditionTag::StreamExists => WritePrecondition::StreamExists,
                    WritePreconditionTag::Any => WritePrecondition::Any,
                }
            }

            pub fn map_snapshot_policy_tag(tag: SnapshotPolicyTag) -> SnapshotPolicy {
                match tag {
                    SnapshotPolicyTag::NoSnapshot => SnapshotPolicy::NoSnapshot,
                    SnapshotPolicyTag::Frequency(frequency) => SnapshotPolicy::Frequency(frequency),
                }
            }
        }

        struct Component;

        struct Session {
            state: ::core::cell::RefCell<Option<<#canonical_ty as ::trogon_decider::Decider>::State>>,
        }

        impl __trogon_decider_bindings::Guest for Component {
            fn descriptor() -> __trogon_decider_bindings::ModuleDescriptor {
                __trogon_decider_bindings::ModuleDescriptor {
                    name: #module_name.to_string(),
                    version: #module_version.to_string(),
                    commands: vec![#(#command_specs),*],
                }
            }

            fn stream_id(
                command: __trogon_decider_bindings::CommandEnvelope,
            ) -> Result<String, __trogon_decider_bindings::CommandDiagnostic> {
                let envelope = command;
                match envelope.type_.as_str() {
                    #(#stream_id_arms,)*
                    other => Err(__trogon_decider_bindings::unknown_command(other)),
                }
            }

            type Session = Session;
        }

        impl __trogon_decider_bindings::GuestSession for Session #bundle_bounds {
            fn new(snapshot: Option<Vec<u8>>) -> Result<Self, __trogon_decider_bindings::SnapshotRestoreError> {
                let state = ::trogon_decider_guest_sdk::load_or_initial::<
                    <#canonical_ty as ::trogon_decider::Decider>::State,
                >(snapshot.as_deref(), #state_schema_version)?;
                Ok(Self {
                    state: ::core::cell::RefCell::new(Some(state)),
                })
            }

            fn evolve(
                &self,
                events: Vec<__trogon_decider_bindings::AnyEnvelope>,
            ) -> Result<(), __trogon_decider_bindings::EvolveError> {
                let mut state = __trogon_decider_bindings::take_state(&self.state)
                    .map_err(__trogon_decider_bindings::EvolveError::InvalidSession)?;
                for envelope in events {
                    state = ::trogon_decider_guest_sdk::evolve_one::<
                        #canonical_ty,
                        __trogon_decider_bindings::AnyEnvelope,
                    >(state, envelope)?;
                }
                *self.state.borrow_mut() = Some(state);
                Ok(())
            }

            fn decide(
                &self,
                command: __trogon_decider_bindings::CommandEnvelope,
            ) -> Result<
                Vec<__trogon_decider_bindings::AnyEnvelope>,
                __trogon_decider_bindings::DecideError,
            > {
                let envelope = command;
                let (state, events) = match envelope.type_.as_str() {
                    #(#decide_arms,)*
                    other => Err(__trogon_decider_bindings::DecideError::Faulted(
                        __trogon_decider_bindings::unknown_command(other),
                    )),
                }?;
                *self.state.borrow_mut() = Some(state);
                Ok(events)
            }

            fn snapshot(&self) -> Option<Vec<u8>> {
                Some(::trogon_decider_guest_sdk::encode_current_state::<
                    <#canonical_ty as ::trogon_decider::Decider>::State,
                >(self.state.borrow().as_ref()?, #state_schema_version))
            }
        }

        __trogon_decider_bindings::export!(Component with_types_in __trogon_decider_bindings);
    };

    expanded.into()
}

struct CommandSpec {
    ty: syn::Type,
    type_url: syn::Expr,
    proto: syn::Type,
    module: syn::LitStr,
    version: syn::LitStr,
    state_schema_version: syn::Expr,
    stream_id: Option<syn::Expr>,
}

impl syn::parse::Parse for CommandSpec {
    fn parse(input: syn::parse::ParseStream<'_>) -> syn::Result<Self> {
        let ty: syn::Type = input.parse()?;
        let content;
        syn::braced!(content in input);
        let mut type_url = None;
        let mut proto = None;
        let mut module = None;
        let mut version = None;
        let mut state_schema_version = None;
        let mut stream_id = None;

        while !content.is_empty() {
            let key: syn::Ident = content.parse()?;
            content.parse::<Token![=]>()?;
            match key.to_string().as_str() {
                "type_url" => type_url = Some(content.parse()?),
                "proto" => proto = Some(content.parse()?),
                "module" => module = Some(content.parse()?),
                "version" => version = Some(content.parse()?),
                "state_schema_version" => state_schema_version = Some(content.parse()?),
                "stream_id" => stream_id = Some(content.parse()?),
                other => return Err(syn::Error::new(key.span(), format!("unknown field '{other}'"))),
            }
            if content.peek(Token![,]) {
                content.parse::<Token![,]>()?;
            }
        }

        Ok(Self {
            ty,
            type_url: type_url.ok_or_else(|| syn::Error::new(input.span(), "missing type_url"))?,
            proto: proto.ok_or_else(|| syn::Error::new(input.span(), "missing proto"))?,
            module: module.ok_or_else(|| syn::Error::new(input.span(), "missing module"))?,
            version: version.ok_or_else(|| syn::Error::new(input.span(), "missing version"))?,
            state_schema_version: state_schema_version
                .ok_or_else(|| syn::Error::new(input.span(), "missing state_schema_version"))?,
            stream_id,
        })
    }
}
