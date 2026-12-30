// compile-flags: -Dmanual_thiserror_from

use std::io;
use std::num::ParseIntError;

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("read failed")]
    Read {
        #[source]
        source: io::Error,
    },
    #[error("invalid number")]
    Parse(#[source] ParseIntError),
}

pub fn manual(input: io::Result<String>) -> Result<u32, ReadError> {
    let text = input.map_err(|source| ReadError::Read { source })?;
    let value = text.parse().map_err(ReadError::Parse)?;
    Ok(value)
}

#[derive(Debug, thiserror::Error)]
pub enum ConvertedError {
    #[error("read failed")]
    Read {
        #[from]
        source: io::Error,
    },
    #[error("invalid number")]
    Parse(#[from] ParseIntError),
}

pub fn redundant(input: io::Result<String>) -> Result<u32, ConvertedError> {
    let text = input.map_err(|error| ConvertedError::Read { source: error })?;
    let value = text.parse().map_err(ConvertedError::Parse)?;
    Ok(value)
}

pub fn automatic(input: io::Result<String>) -> Result<u32, ConvertedError> {
    Ok(input?.parse()?)
}

#[derive(Debug, thiserror::Error)]
#[error("read failed")]
pub struct FileInputError {
    source: io::Error,
}

pub async fn implicit(input: io::Result<()>) -> Result<(), FileInputError> {
    input.map_err(|source| FileInputError { source })?;
    Ok(())
}

fn main() {}
