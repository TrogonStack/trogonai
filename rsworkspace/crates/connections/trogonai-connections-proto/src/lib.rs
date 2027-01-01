//! Connector control protobuf types: catalog, connections, grants, account claims,
//! authorization attempts, provider apps and their administration.

#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "buffa-codegen emits each message's view module beside the message it views, so the generated tree is cyclic by construction and is not edited here"
    )
)]
mod r#gen;

pub use r#gen::trogonai;
pub use trogonai::connections::{
    access, account_claims, administration, admission, authorization_attempts, catalog, connections, control, grants,
    provider_apps, resources,
};
