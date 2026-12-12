//! `#[function]` attribute macro for durable-nats-sdk.
//!
//! Transforms an `async fn` into code that registers a durable function closure
//! by generating a free function of the same name that wraps the original in the
//! SDK's `DurableFn` signature (`async fn(Context, Vec<Value>) -> Result<Value>`).
//!
//! # Example
//!
//! ```ignore
//! use durable_nats_macros::function;
//! use durable_nats_sdk::context::Context;
//! use durable_nats_sdk::error::Result;
//! use durable_nats_sdk::wire::Value;
//! use durable_nats_sdk::codec;
//!
//! #[function]
//! async fn add(ctx: Context, x: i32, y: i32) -> Result<i32> {
//!     Ok(x + y)
//! }
//! ```
//!
//! The macro emits a replacement `async fn add(ctx: Context, args: Vec<Value>) -> Result<Value>`
//! that:
//! 1. Decodes each typed argument from `args[i]` via `codec::decode`.
//! 2. Calls the original body.
//! 3. Encodes the return value via `codec::encode`.

mod lint;

use proc_macro::TokenStream;
use proc_macro2::Span;
use quote::quote;
use quote::quote_spanned;
use syn::punctuated::Punctuated;
use syn::{parse_macro_input, FnArg, Ident, ItemFn, PatType, ReturnType, Token, Type};

/// Attribute macro that transforms a typed `async fn` into a durable function
/// with the `(Context, Vec<Value>) -> Result<Value>` signature required by the SDK.
///
/// The first parameter MUST be `ctx: Context`. Remaining parameters are decoded
/// from `args` using `durable_nats_sdk::codec::decode` in order.
///
/// # Determinism lint
///
/// Direct nondeterministic calls in the body (`SystemTime::now`, `Instant::now`,
/// `Utc::now`, `Local::now`, `rand::*`, `thread_rng`, `Uuid::new_v4`, `env::var`,
/// `std::fs::*`, `tokio::fs::*`, `reqwest::*`, `thread::sleep`, `time::sleep`),
/// reads of the worker-local attempt counter (`ctx.retry_attempt()`,
/// `ctx.attempt()`), and direct ambient recorded-value samplers
/// (`Uuid::sample`, `UnitInterval::sample`, `EpochMillis::now`) produce a
/// compile-time warning that names the `ctx` replacement. Stable Rust has no
/// warning API for proc macros, so each hit emits a call to a `#[deprecated]`
/// item spanned at the offending path. Opt out per function with
/// `#[function(allow_nondeterminism)]`. The lint reads tokens only: it does not
/// resolve `use` aliases and does not follow calls into other functions.
///
/// Decode failures are returned as terminal `ClientError` values. This lets the
/// worker reject malformed input while releasing the acquired task lease.
#[proc_macro_attribute]
pub fn function(attr: TokenStream, item: TokenStream) -> TokenStream {
    let args = parse_macro_input!(attr with Punctuated::<Ident, Token![,]>::parse_terminated);
    let mut allow_nondeterminism = false;
    for arg in &args {
        if arg == "allow_nondeterminism" {
            allow_nondeterminism = true;
        } else {
            return syn::Error::new(
                arg.span(),
                "unknown option; expected `allow_nondeterminism`",
            )
            .to_compile_error()
            .into();
        }
    }
    let input = parse_macro_input!(item as ItemFn);

    let vis = &input.vis;
    let fn_name = &input.sig.ident;
    let body = &input.block;

    let lint_warnings: Vec<proc_macro2::TokenStream> = if allow_nondeterminism {
        Vec::new()
    } else {
        lint::find(quote! { #body })
            .into_iter()
            .map(|finding| {
                let span = finding.span.0;
                let note = finding.message();
                quote_spanned! {span=>
                    {
                        #[deprecated(note = #note)]
                        #[allow(dead_code)]
                        fn nondeterministic_call() {}
                        nondeterministic_call();
                    }
                }
            })
            .collect()
    };
    let asyncness = &input.sig.asyncness;

    // Collect parameters after the first `ctx: Context`.
    let params: Vec<&PatType> = input
        .sig
        .inputs
        .iter()
        .skip(1) // skip `ctx`
        .filter_map(|arg| {
            if let FnArg::Typed(pt) = arg {
                Some(pt)
            } else {
                None
            }
        })
        .collect();

    // Generate decode statements for each typed parameter.
    let decode_stmts: Vec<proc_macro2::TokenStream> = params
        .iter()
        .enumerate()
        .map(|(i, pt)| {
            let pat = &pt.pat;
            let ty = &pt.ty;
            let idx = syn::Index::from(i);
            quote! {
                let #pat: #ty = {
                    let raw = match args.get(#idx).cloned() {
                        Some(raw) => raw,
                        None => {
                            return Err(::durable_nats_sdk::error::ClientError::Terminal(
                                format!("missing argument {}", #idx),
                            ));
                        }
                    };
                    match ::durable_nats_sdk::codec::decode::<#ty>(&raw) {
                        Ok(Some(value)) => value,
                        Ok(None) => {
                            return Err(::durable_nats_sdk::error::ClientError::Terminal(
                                format!("missing argument {}", #idx),
                            ));
                        }
                        Err(error) => {
                            return Err(::durable_nats_sdk::error::ClientError::Terminal(
                                format!("failed to decode argument {}: {}", #idx, error),
                            ));
                        }
                    }
                };
            }
        })
        .collect();

    // Rebuild the original param list (ctx + typed params) for the inner call.
    let inner_args: Vec<proc_macro2::TokenStream> = std::iter::once(quote! { ctx })
        .chain(params.iter().map(|pt| {
            let pat = &pt.pat;
            quote! { #pat }
        }))
        .collect();

    // Extract the inner return type (strip `Result<T>` wrapper if possible so we
    // can encode the inner value). We keep it simple: the inner function returns
    // `Result<InnerT>` and we encode `InnerT`.
    let inner_ret_ty: proc_macro2::TokenStream = match &input.sig.output {
        ReturnType::Default => quote! { () },
        ReturnType::Type(_, ty) => {
            // Try to unwrap Result<T> → T. We do this by checking if the type
            // is a path ending in `Result` with one generic argument.
            extract_result_inner(ty).unwrap_or_else(|| quote! { #ty })
        }
    };

    // Reconstruct parameter list for the inner fn signature.
    let inner_params: Vec<proc_macro2::TokenStream> =
        input.sig.inputs.iter().map(|arg| quote! { #arg }).collect();

    let inner_fn_name = syn::Ident::new(&format!("__durable_inner_{fn_name}"), Span::call_site());

    let expanded = quote! {
        // Private inner function that preserves the original typed signature.
        #[allow(dead_code)]
        #asyncness fn #inner_fn_name(#(#inner_params),*) -> ::durable_nats_sdk::error::Result<#inner_ret_ty> {
            #(#lint_warnings)*
            #body
        }

        // Public wrapper with the SDK DurableFn signature.
        #[allow(dead_code)]
        #vis #asyncness fn #fn_name(
            ctx: ::durable_nats_sdk::context::Context,
            args: ::std::vec::Vec<::durable_nats_sdk::wire::Value>,
        ) -> ::durable_nats_sdk::error::Result<::durable_nats_sdk::wire::Value> {
            #(#decode_stmts)*
            let result = #inner_fn_name(#(#inner_args),*).await?;
            ::durable_nats_sdk::codec::encode(&result)
        }
    };

    TokenStream::from(expanded)
}

/// Try to extract `T` from a `Result<T, …>` or `Result<T>` type.
fn extract_result_inner(ty: &Type) -> Option<proc_macro2::TokenStream> {
    if let Type::Path(tp) = ty {
        let last = tp.path.segments.last()?;
        if last.ident != "Result" {
            return None;
        }
        if let syn::PathArguments::AngleBracketed(args) = &last.arguments {
            if let Some(syn::GenericArgument::Type(inner)) = args.args.first() {
                return Some(quote! { #inner });
            }
        }
    }
    None
}
