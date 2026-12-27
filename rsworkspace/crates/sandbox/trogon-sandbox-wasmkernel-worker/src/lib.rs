//! A sandbox worker whose leases are wasmkernel guests: an Alpine Linux under CPU emulation in WebAssembly, one
//! `trogon-sandbox-wasmkernel-host` process for each lease.

mod admitted_spec;
mod commands;
mod config;
mod constants;
mod files;
mod host;
mod lease;
mod lease_dirs;
mod lease_dirs_error;
mod operations;
mod profile;
mod provider;
mod provider_error;
mod refusal;
mod script_output;
mod spec_admission;
mod spec_admission_error;
mod template_name;
mod template_name_error;
mod who;
mod worker;
mod working_dir;

pub use config::WasmkernelConfig;
pub use host::HostProgram;
pub use profile::capability_profile;
pub use template_name::TemplateName;
pub use template_name_error::TemplateNameError;
pub use worker::serve;
