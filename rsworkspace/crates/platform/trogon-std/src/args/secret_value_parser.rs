use std::ffi::OsStr;
use std::fmt::Display;
use std::marker::PhantomData;
use std::str::FromStr;

use clap::builder::TypedValueParser;
use clap::error::{ContextKind, ContextValue, ErrorKind};

/// Parses a secret argument with its [`FromStr`] impl, and on rejection
/// reports why without quoting the value, which clap's default parser does.
///
/// A secret type opts in through `clap::builder::ValueParserFactory` with
/// `type Parser = SecretValueParser<Self>`, so every argument of that type
/// uses it.
pub struct SecretValueParser<T>(PhantomData<fn() -> T>);

impl<T> SecretValueParser<T> {
    #[must_use]
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<T> Default for SecretValueParser<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Clone for SecretValueParser<T> {
    fn clone(&self) -> Self {
        Self::new()
    }
}

impl<T> TypedValueParser for SecretValueParser<T>
where
    T: FromStr + Clone + Send + Sync + 'static,
    T::Err: Display,
{
    type Value = T;

    fn parse_ref(&self, cmd: &clap::Command, arg: Option<&clap::Arg>, value: &OsStr) -> Result<T, clap::Error> {
        let reason = match value.to_str().map(T::from_str) {
            Some(Ok(parsed)) => return Ok(parsed),
            Some(Err(error)) => error.to_string(),
            None => "the value is not valid UTF-8".to_string(),
        };
        let message = match arg {
            Some(arg) => format!("invalid value for '{arg}': {reason}"),
            None => reason,
        };
        let mut rejection = clap::Error::raw(ErrorKind::ValueValidation, message).format(&mut cmd.clone());
        if let Some(arg) = arg {
            rejection.insert(ContextKind::InvalidArg, ContextValue::String(arg.to_string()));
        }
        Err(rejection)
    }
}
