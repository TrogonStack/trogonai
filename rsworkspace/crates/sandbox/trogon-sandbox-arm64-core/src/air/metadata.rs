use super::{AirError, Record, Scalar, buffer_address_space::BufferAddressSpace, ir::Coordinate};
use std::borrow::Cow;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Argument {
    Buffer {
        binding: u32,
        read_only: bool,
        scalar: Scalar,
        address_space: Option<BufferAddressSpace>,
    },
    Position {
        coordinate: Coordinate,
        lanes: u8,
    },
}

enum Metadata<'a> {
    Text(Cow<'a, [u8]>),
    Value(u64),
    Tuple(&'a [u64]),
    Other,
}

struct Directory<'a> {
    entries: Vec<Metadata<'a>>,
    kernels: &'a [u64],
}

fn record_bytes(record: &Record) -> Result<Vec<u8>, AirError> {
    if !record.blob.is_empty() {
        if !record.fields.is_empty() {
            return Err(AirError::Invalid);
        }
        return Ok(record.blob.clone());
    }
    record
        .fields
        .iter()
        .map(|&byte| u8::try_from(byte).map_err(|_| AirError::Invalid))
        .collect()
}

fn string_length(table: &[u8], bit: &mut usize) -> Result<usize, AirError> {
    let mut length = 0u64;
    for shift in (0..64).step_by(5) {
        let mut group = 0u8;
        for i in 0..6 {
            let byte = *table.get(*bit / 8).ok_or(AirError::Invalid)?;
            group |= ((byte >> (*bit % 8)) & 1) << i;
            *bit = bit.checked_add(1).ok_or(AirError::Limit)?;
        }
        let payload = u64::from(group & 31);
        if payload > u64::MAX >> shift {
            return Err(AirError::Invalid);
        }
        length |= payload << shift;
        if group & 32 == 0 {
            return usize::try_from(length).map_err(|_| AirError::Limit);
        }
    }
    Err(AirError::Invalid)
}

fn strings<'a>(record: &'a Record, entries: &mut Vec<Metadata<'a>>) -> Result<(), AirError> {
    let &[count, offset] = record.fields.as_slice() else {
        return Err(AirError::Invalid);
    };
    let count = usize::try_from(count).map_err(|_| AirError::Limit)?;
    let offset = usize::try_from(offset).map_err(|_| AirError::Limit)?;
    let (lengths, mut text) = record.blob.split_at_checked(offset).ok_or(AirError::Invalid)?;
    if count > lengths.len().saturating_mul(8) / 6 {
        return Err(AirError::Invalid);
    }
    entries.try_reserve(count).map_err(|_| AirError::Limit)?;
    let mut bit = 0;
    for _ in 0..count {
        let len = string_length(lengths, &mut bit)?;
        let (s, rest) = text.split_at_checked(len).ok_or(AirError::Invalid)?;
        entries.push(Metadata::Text(Cow::Borrowed(s)));
        text = rest;
    }
    if !text.is_empty() {
        return Err(AirError::Invalid);
    }
    Ok(())
}

impl<'a> Directory<'a> {
    fn read(records: &'a [Record]) -> Result<Self, AirError> {
        let mut entries = Vec::new();
        let mut name = None;
        let mut kernels = None;
        for record in records {
            if name.is_some() && record.code != 10 {
                return Err(AirError::Invalid);
            }
            match record.code {
                1 => entries.push(Metadata::Text(Cow::Owned(record_bytes(record)?))),
                2 => {
                    let &[_, value] = record.fields.as_slice() else {
                        return Err(AirError::Invalid);
                    };
                    entries.push(Metadata::Value(value));
                }
                3 | 5 => entries.push(Metadata::Tuple(&record.fields)),
                4 => name = Some(record_bytes(record)? == b"air.kernel"),
                10 => {
                    if name.take().ok_or(AirError::Invalid)? && kernels.replace(record.fields.as_slice()).is_some() {
                        return Err(AirError::Invalid);
                    }
                }
                35 => strings(record, &mut entries)?,
                // Kind definitions, attachments and the lazy index allocate no metadata IDs.
                6 | 11 | 36 | 38 | 39 => {}
                // Debug descriptors occupy IDs even when the compute interface never references them.
                7..=9 | 12..=34 | 37 | 40..=47 => entries.push(Metadata::Other),
                _ => return Err(AirError::Unsupported),
            }
        }
        if name.is_some() {
            return Err(AirError::Invalid);
        }
        Ok(Self {
            entries,
            kernels: kernels.ok_or(AirError::Invalid)?,
        })
    }

    fn entry(&self, id: u64) -> Result<&Metadata<'a>, AirError> {
        self.entries
            .get(usize::try_from(id).map_err(|_| AirError::Invalid)?)
            .ok_or(AirError::Invalid)
    }

    // Ordinary tuple operands use zero for null and otherwise carry the metadata ID plus one.
    // Named metadata operands carry the ID directly.
    fn operand(&self, reference: u64) -> Result<&Metadata<'a>, AirError> {
        self.entry(reference.checked_sub(1).ok_or(AirError::Invalid)?)
    }

    fn tuple(&self, reference: u64) -> Result<&'a [u64], AirError> {
        match self.operand(reference)? {
            Metadata::Tuple(values) => Ok(values),
            _ => Err(AirError::Invalid),
        }
    }

    fn text(&self, reference: u64) -> Result<&[u8], AirError> {
        match self.operand(reference)? {
            Metadata::Text(value) => Ok(value),
            _ => Err(AirError::Invalid),
        }
    }

    fn integer(&self, reference: u64, integers: &[Option<u64>]) -> Result<u32, AirError> {
        let Metadata::Value(id) = self.operand(reference)? else {
            return Err(AirError::Invalid);
        };
        let index = usize::try_from(*id).map_err(|_| AirError::Invalid)?;
        let value = integers.get(index).copied().flatten().ok_or(AirError::Invalid)?;
        u32::try_from(value).map_err(|_| AirError::Invalid)
    }

    fn parameters(&self, function_id: u64) -> Result<&'a [u64], AirError> {
        let mut parameters = None;
        for &id in self.kernels {
            let Metadata::Tuple(descriptor) = self.entry(id)? else {
                return Err(AirError::Invalid);
            };
            let &[function, _, arguments, ..] = *descriptor else {
                return Err(AirError::Invalid);
            };
            let Metadata::Value(value) = self.operand(function)? else {
                return Err(AirError::Invalid);
            };
            if *value == function_id && parameters.replace(self.tuple(arguments)?).is_some() {
                return Err(AirError::Invalid);
            }
        }
        parameters.ok_or(AirError::Invalid)
    }
}

fn assign<T>(target: &mut Option<T>, value: T) -> Result<(), AirError> {
    if target.replace(value).is_some() {
        Err(AirError::Invalid)
    } else {
        Ok(())
    }
}

fn next(fields: &mut std::slice::Iter<'_, u64>) -> Result<u64, AirError> {
    fields.next().copied().ok_or(AirError::Invalid)
}

fn argument(md: &Directory<'_>, values: &[u64], integers: &[Option<u64>]) -> Result<(usize, Argument), AirError> {
    let mut fields = values.iter();
    let index = md.integer(next(&mut fields)?, integers)? as usize;
    let role = md.text(next(&mut fields)?)?;
    let coordinate = match role {
        b"air.buffer" => None,
        b"air.thread_position_in_grid" => Some(Coordinate::Global),
        b"air.thread_position_in_threadgroup" => Some(Coordinate::Local),
        b"air.threadgroup_position_in_grid" => Some(Coordinate::Group),
        _ => return Err(AirError::Unsupported),
    };
    let mut binding = None;
    let mut read_only = None;
    let mut address_space = None;
    let mut type_name = None;
    let mut byte_size = None;
    let mut buffer_size = None;
    while let Some(&key) = fields.next() {
        match md.text(key)? {
            b"air.location_index" => {
                assign(&mut binding, md.integer(next(&mut fields)?, integers)?)?;
                if md.integer(next(&mut fields)?, integers)? != 1 {
                    return Err(AirError::Unsupported);
                }
            }
            b"air.read" => assign(&mut read_only, true)?,
            b"air.read_write" | b"air.write" => assign(&mut read_only, false)?,
            b"air.address_space" => assign(&mut address_space, md.integer(next(&mut fields)?, integers)?)?,
            b"air.arg_type_name" => assign(&mut type_name, md.text(next(&mut fields)?)?)?,
            b"air.arg_type_size" => assign(&mut byte_size, md.integer(next(&mut fields)?, integers)?)?,
            b"air.buffer_size" => assign(&mut buffer_size, md.integer(next(&mut fields)?, integers)?)?,
            b"air.arg_type_align_size" => {
                if !md.integer(next(&mut fields)?, integers)?.is_power_of_two() {
                    return Err(AirError::Invalid);
                }
            }
            b"air.arg_name" => {
                md.text(next(&mut fields)?)?;
            }
            _ => return Err(AirError::Unsupported),
        }
    }
    let name = type_name.ok_or(AirError::Invalid)?;
    let result = if let Some(coordinate) = coordinate {
        if binding.is_some() || read_only.is_some() || address_space.is_some() || buffer_size.is_some() {
            return Err(AirError::Invalid);
        }
        let lanes = match name {
            b"uint" => 1,
            b"uint2" => 2,
            b"uint3" => 3,
            _ => return Err(AirError::Unsupported),
        };
        Argument::Position { coordinate, lanes }
    } else {
        let read_only = read_only.ok_or(AirError::Invalid)?;
        if address_space.is_some_and(|space| space != 1 && !(space == 2 && read_only))
            || byte_size.is_some_and(|size| size != 4)
            || buffer_size.is_some_and(|size| size != 4)
        {
            return Err(AirError::Unsupported);
        }
        let scalar = match name {
            b"uint" => Scalar::U32,
            b"int" => Scalar::I32,
            b"float" => Scalar::F32,
            _ => return Err(AirError::Unsupported),
        };
        Argument::Buffer {
            binding: binding.ok_or(AirError::Invalid)?,
            read_only,
            scalar,
            address_space: address_space
                .map(|space| BufferAddressSpace::try_from(u64::from(space)))
                .transpose()?,
        }
    };
    Ok((index, result))
}

pub(super) fn arguments(
    records: &[Record],
    module_integers: &[Option<u64>],
    function_id: u64,
) -> Result<Vec<Argument>, AirError> {
    let directory = Directory::read(records)?;
    let parameters = directory.parameters(function_id)?;
    let mut ordered = vec![None; parameters.len()];
    let mut bindings = BTreeSet::new();
    for &parameter in parameters {
        let (index, arg) = argument(&directory, directory.tuple(parameter)?, module_integers)?;
        if let Argument::Buffer { binding, .. } = arg
            && !bindings.insert(binding)
        {
            return Err(AirError::Invalid);
        }
        assign(ordered.get_mut(index).ok_or(AirError::Invalid)?, arg)?;
    }
    ordered.into_iter().map(|arg| arg.ok_or(AirError::Invalid)).collect()
}

#[cfg(test)]
mod tests;
