// compile-flags: -Dmanual_thiserror_from

use std::io;

type WriteFailure = io::Error;

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("read failed")]
    Read {
        #[source]
        source: io::Error,
    },
    #[error("write failed")]
    Write(#[source] WriteFailure),
}

pub fn ambiguous(input: io::Result<()>, output: io::Result<()>) -> Result<(), FileError> {
    input.map_err(|source| FileError::Read { source })?;
    output.map_err(FileError::Write)?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("read failed")]
    Read {
        #[source]
        source: io::Error,
    },
    #[error("invalid line {line}")]
    Parse {
        line: usize,
        #[source]
        source: std::num::ParseIntError,
    },
}

pub fn contextual(input: io::Result<String>, line: usize) -> Result<u32, ReadError> {
    let text = input.map_err(|source| ReadError::Read {
        source: io::Error::other(source),
    })?;
    let value = text.parse().map_err(|source| ReadError::Parse { line, source })?;
    Ok(value)
}

pub fn returned(input: io::Result<()>) -> Result<(), ReadError> {
    input.map_err(|source| ReadError::Read { source })
}

pub fn counted(input: io::Result<()>, failures: &mut usize) -> Result<(), ReadError> {
    input.map_err(|source| {
        *failures += 1;
        ReadError::Read { source }
    })?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum DisplayError {
    #[error("read failed: {0}")]
    Read(io::Error),
}

pub fn display_only(input: io::Result<()>) -> Result<(), DisplayError> {
    input.map_err(DisplayError::Read)?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[error("load failed")]
pub struct LoadError(#[from] ReadError);

pub fn chained(input: io::Result<()>) -> Result<(), LoadError> {
    input.map_err(|source| ReadError::Read { source })?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum CustomError {
    #[error("read failed")]
    Read(#[source] io::Error),
    #[error("unavailable")]
    Unavailable,
}

impl From<io::Error> for CustomError {
    fn from(_: io::Error) -> Self {
        Self::Unavailable
    }
}

pub fn intentional(input: io::Result<()>) -> Result<(), CustomError> {
    input.map_err(CustomError::Read)?;
    Ok(())
}

pub enum PlainError {
    Read { source: io::Error },
}

pub fn plain(input: io::Result<()>) -> Result<(), PlainError> {
    input.map_err(|source| PlainError::Read { source })?;
    Ok(())
}

pub struct CustomResult(io::Result<()>);

impl CustomResult {
    fn map_err(self, wrap: impl FnOnce(io::Error) -> ReadError) -> Result<(), ReadError> {
        self.0.map_err(wrap)
    }
}

pub fn unrelated(input: CustomResult) -> Result<(), ReadError> {
    input.map_err(|source| ReadError::Read { source })?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[error("read failed")]
pub struct OptionalError(#[source] Option<io::Error>);

pub fn optional(input: Result<(), Option<io::Error>>) -> Result<(), OptionalError> {
    input.map_err(OptionalError)?;
    Ok(())
}

fn main() {}
