mod bitstream;
mod buffer_address_space;
mod flow;
mod ir;
mod metadata;

use bitstream::Block;
use ir::{Type, Value};
use metadata::arguments;

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AirError {
    #[error("invalid Metal shader bitcode")]
    Invalid,
    #[error("unsupported Metal compute operation or parameter")]
    Unsupported,
    #[error("Metal shader exceeds translation limits")]
    Limit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Scalar {
    U32,
    I32,
    F32,
}

struct Record {
    code: u64,
    fields: Vec<u64>,
    blob: Vec<u8>,
}

fn types(block: &Block) -> Result<Vec<Type>, AirError> {
    let mut types = Vec::new();
    let mut count = None;
    for r in &block.records {
        types.push(match (r.code, r.fields.as_slice()) {
            (1, [n]) if count.is_none() && types.is_empty() => {
                count = Some(*n);
                continue;
            }
            (2, []) => Type::Void,
            (3, []) => Type::Float,
            (7, [n]) => Type::Int(*n),
            (8, [element, space]) => Type::Pointer {
                element: *element,
                space: *space,
            },
            (11, [length, element]) => Type::Array {
                length: *length,
                element: *element,
            },
            (12, [n, element]) => Type::Vector {
                lanes: *n,
                element: *element,
            },
            (21, [0, result, params @ ..]) => Type::Function {
                result: *result,
                params: params.to_vec(),
            },
            _ => Type::Other,
        });
    }
    if count != Some(types.len() as u64) {
        return Err(AirError::Invalid);
    }
    Ok(types)
}

fn constants(block: &Block, types: &[Type], values: &mut Vec<Value>) -> Result<(), AirError> {
    let mut type_id = None;
    let mut ty = &Type::Other;
    for rec in &block.records {
        let v = match (rec.code, rec.fields.as_slice()) {
            (1, [index]) => {
                type_id = Some(*index);
                ty = types
                    .get(usize::try_from(*index).map_err(|_| AirError::Invalid)?)
                    .ok_or(AirError::Invalid)?;
                continue;
            }
            (3, []) => Value::Undefined(type_id.ok_or(AirError::Invalid)?),
            (2, []) if matches!(ty, Type::Int(1)) => Value::Boolean(false),
            (2, []) if matches!(ty, Type::Int(32 | 64)) => Value::Integer(0),
            (4, [encoded]) if matches!(ty, Type::Int(32 | 64)) => {
                let n = match *encoded {
                    1 => i64::MIN,
                    n if n & 1 != 0 => -((n >> 1) as i64),
                    n => (n >> 1) as i64,
                };
                if matches!(ty, Type::Int(32)) {
                    Value::Integer(n as u32 as u64)
                } else {
                    Value::Integer(n as u64)
                }
            }
            (2, []) if matches!(ty, Type::Float) => Value::Float(0),
            (6, [bits]) if matches!(ty, Type::Float) => {
                Value::Float((*bits).try_into().map_err(|_| AirError::Invalid)?)
            }
            _ => Value::Other,
        };
        values.push(v);
    }
    Ok(())
}

fn metadata_integers(values: &[Value]) -> Vec<Option<u64>> {
    values
        .iter()
        .map(|value| if let Value::Integer(n) = value { Some(*n) } else { None })
        .collect()
}

/// Translate an AIR compute entry point for a concrete workgroup size.
pub fn translate(bitcode: &[u8], name: &str, group: [u32; 3]) -> Result<Vec<u8>, AirError> {
    let invocations = group
        .into_iter()
        .try_fold(1u32, |n, v| n.checked_mul(v))
        .ok_or(AirError::Limit)?;
    if !(1..=1024).contains(&invocations) {
        return Err(AirError::Limit);
    }
    let root = bitstream::parse(bitcode)?;
    let module = root.child(8)?;
    if !module.records.iter().any(|r| r.code == 1 && r.fields == [2]) {
        return Err(AirError::Unsupported);
    }
    let string_table = root
        .child(23)?
        .records
        .iter()
        .find(|r| r.code == 1)
        .ok_or(AirError::Invalid)?;
    let types = types(module.child(17)?)?;
    let mut values = Vec::new();
    let mut entry = None;
    let mut body_index = 0;
    for record in &module.records {
        match record.code {
            8 => {
                let [offset, length, signature, _, declaration, ..] = record.fields.as_slice() else {
                    return Err(AirError::Invalid);
                };
                let start = usize::try_from(*offset).map_err(|_| AirError::Invalid)?;
                let size = usize::try_from(*length).map_err(|_| AirError::Invalid)?;
                let symbol = string_table
                    .blob
                    .get(start..start.checked_add(size).ok_or(AirError::Invalid)?)
                    .ok_or(AirError::Invalid)?;
                if *declaration == 0 {
                    if symbol == name.as_bytes()
                        && entry.replace((values.len() as u64, *signature, body_index)).is_some()
                    {
                        return Err(AirError::Invalid);
                    }
                    body_index += 1;
                }
                values.push(match (*declaration, symbol) {
                    (1, b"air.wg.barrier") => Value::Barrier { signature: *signature },
                    (1, b"air.fma.f32") => Value::Fma { signature: *signature },
                    (1, b"air.convert.f.f32.u.i32") => Value::UIntToFloat { signature: *signature },
                    (1, b"air.convert.u.i32.f.f32") => Value::FloatToUInt { signature: *signature },
                    (1, b"air.fast_sqrt.f32") => Value::FastSqrt { signature: *signature },
                    (1, b"air.fast_clamp.f32") => Value::FastClamp { signature: *signature },
                    (1, b"air.fast_cos.f32") => Value::FastCos { signature: *signature },
                    (1, b"air.fast_fmin.f32") => Value::FastFmin { signature: *signature },
                    _ => Value::Other,
                });
            }
            7 => {
                let value = match record.fields.as_slice() {
                    [_, _, element, 14, initializer, 3 | 9, ..] if *initializer != 0 => Value::Workgroup {
                        element: *element,
                        initializer: usize::try_from(initializer - 1).map_err(|_| AirError::Invalid)?,
                    },
                    _ => Value::Other,
                };
                values.push(value);
            }
            9 | 14 | 18 => values.push(Value::Other),
            _ => {}
        }
    }
    let (function, signature, index) = entry.ok_or(AirError::Invalid)?;
    for block in module.children.iter().filter(|b| b.id == 11) {
        constants(block, &types, &mut values)?;
    }
    let integers = metadata_integers(&values);
    let args = arguments(&module.child(15)?.records, &integers, function)?;
    let Type::Function { result, params } = types
        .get(usize::try_from(signature).map_err(|_| AirError::Invalid)?)
        .ok_or(AirError::Invalid)?
    else {
        return Err(AirError::Invalid);
    };
    if !matches!(types.get(*result as usize), Some(Type::Void)) || params.len() != args.len() {
        return Err(AirError::Unsupported);
    }
    let body = module
        .children
        .iter()
        .filter(|b| b.id == 12)
        .nth(index)
        .ok_or(AirError::Invalid)?;
    flow::emit(&types, &args, params, values, body, group)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boolean_null_remains_typed_and_is_not_a_metadata_integer() -> Result<(), AirError> {
        let block = Block {
            id: 11,
            records: vec![
                Record {
                    code: 1,
                    fields: vec![0],
                    blob: vec![],
                },
                Record {
                    code: 2,
                    fields: vec![],
                    blob: vec![],
                },
            ],
            children: vec![],
        };
        let mut values = Vec::new();
        constants(&block, &[Type::Int(1)], &mut values)?;
        assert!(matches!(values.as_slice(), [Value::Boolean(false)]));
        assert_eq!(metadata_integers(&values), [None]);
        Ok(())
    }
}
