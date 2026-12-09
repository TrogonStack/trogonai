use super::{Error, Metal, Slot};
use crate::Machine;
use std::collections::BTreeMap;

use trogon_sandbox_compute::commands::{self, Command};

#[derive(Default)]
struct Encoder {
    pipeline: Option<u64>,
    slots: BTreeMap<u32, Slot>,
    dynamic: u32,
}

impl Encoder {
    fn set_offset(&mut self, index: u32, offset: usize) -> Result<(), Error> {
        let Some(Slot::Buffer { offset: current, .. }) = self.slots.get_mut(&index) else {
            return Err(Error::Invalid);
        };
        *current = offset;
        Ok(())
    }
}

fn decode(bytes: &[u8]) -> Result<Vec<Command>, Error> {
    commands::decode(bytes).map_err(command_error)
}
#[cfg(test)]
fn next_command(bytes: &mut &[u8]) -> Result<Command, Error> {
    commands::next_command(bytes).map_err(command_error)
}
fn command_error(error: commands::Error) -> Error {
    match error {
        commands::Error::Invalid => Error::Invalid,
        commands::Error::Unsupported => Error::Unsupported,
        commands::Error::Limit => Error::Limit,
    }
}

pub(super) fn commit(gpu: &mut Metal, m: &mut Machine, bytes: &[u8]) -> Result<(), Error> {
    let mut encoder = Encoder::default();
    for command in decode(bytes)? {
        match command {
            Command::Begin => encoder = Encoder::default(),
            Command::End => {}
            Command::Pipeline(handle) => {
                gpu.require_pipeline(handle)?;
                encoder.pipeline = Some(handle);
            }
            Command::Buffer { index, handle, offset } => {
                encoder.slots.insert(index, Slot::Buffer { handle, offset });
            }
            Command::Offset { index, offset } => encoder.set_offset(index, offset)?,
            Command::Bytes { index, bytes } => {
                encoder.slots.insert(index, Slot::Bytes(bytes));
            }
            Command::ThreadgroupMemory(size) => encoder.dynamic = size,
            Command::Dispatch {
                grid,
                group,
                as_threads,
            } => {
                let pipeline = encoder.pipeline.ok_or(Error::Invalid)?;
                gpu.dispatch(m, pipeline, &encoder.slots, grid, group, as_threads, encoder.dynamic)?;
            }
            Command::Copy {
                src,
                from,
                dst,
                to,
                count,
            } => gpu.blit_copy(m, src, from, dst, to, count)?,
            Command::Fill {
                dst,
                offset,
                count,
                value,
            } => gpu.blit_fill(m, dst, offset, count, value)?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
