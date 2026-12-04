//! Zero-cost abstraction for environment variable access.
//!
//! # Examples
//!
//! ```
//! use trogon_std::env::{ReadEnv, SystemEnv};
//!
//! fn get_database_url<E: ReadEnv>(env: &E) -> String {
//!     env.var("DATABASE_URL")
//!         .unwrap_or_else(|_| "postgres://localhost".to_string())
//! }
//!
//! let url = get_database_url(&SystemEnv);
//! ```
//!
//! ```ignore
//! use trogon_std::env::{ReadEnv, InMemoryEnv};
//!
//! let env = InMemoryEnv::new();
//! env.set("DATABASE_URL", "postgres://test"); // &self — no `mut` needed
//!
//! assert_eq!(
//!     get_database_url(&env),
//!     "postgres://test",
//! );
//! ```

mod enumerate_env;
mod in_memory;
mod read_env;
mod system;

pub use enumerate_env::EnumerateEnv;
#[cfg(any(test, feature = "test-support"))]
pub use in_memory::InMemoryEnv;
pub use read_env::ReadEnv;
pub use system::SystemEnv;

/// Reads a variable, treating one that is present but blank as absent: a
/// deployment that renders an unset variable as the empty string means the
/// default, not an empty value.
pub fn non_blank_var<E: ReadEnv>(env: &E, key: &str) -> Option<String> {
    env.var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}
