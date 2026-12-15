use super::*;

#[test]
fn exact_fma_calls_with_fast_math_emit_a_value_and_include_helpers_once() -> Result<()> {
    let types = [
        Type::Float,
        Type::Function {
            result: 0,
            params: vec![0, 0, 0],
        },
    ];
    let values = vec![
        Value::Fma { signature: 1 },
        Value::Float(0x3f800000),
        Value::Float(0),
        Value::Float(0),
    ];
    assert!(matches!(values[0], Value::Fma { signature: 1 }));
    let flags = (1 << 15) | (1 << 17);
    let body = function(&[
        (1, &[1]),
        (34, &[0, flags, 0xff, 1, 4, 3, 2, 1]),
        (34, &[0, flags, 0xff, 1, 5, 1, 3, 2]),
        (10, &[]),
    ]);
    let result = emit(&types, &[], &[], values, &body, [1; 3])?;
    let envelope: serde_json::Value = serde_json::from_slice(&result).map_err(|_| AirError::Invalid)?;
    let shader = envelope["wgsl"].as_str().ok_or(AirError::Invalid)?;
    assert!(shader.contains("v4 = air_exact_fma_f32("));
    assert!(shader.contains("v5 = air_exact_fma_f32(v4,"));
    assert_eq!(shader.matches("fn air_exact_fma_f32(").count(), 1);
    assert!(!shader.contains("workgroupBarrier();"));
    Ok(())
}

#[test]
fn exact_uint_to_float_call_preserves_the_unsigned_word() -> Result<()> {
    let types = [
        Type::Float,
        Type::Int(32),
        Type::Function {
            result: 0,
            params: vec![1],
        },
    ];
    let values = vec![Value::UIntToFloat { signature: 2 }, Value::Integer(u64::from(u32::MAX))];
    assert!(matches!(values[0], Value::UIntToFloat { signature: 2 }));
    let body = function(&[(1, &[1]), (34, &[0, (1 << 15) | (1 << 17), 0xff, 2, 2, 1]), (10, &[])]);
    let result = emit(&types, &[], &[], values, &body, [1; 3])?;
    let envelope: serde_json::Value = serde_json::from_slice(&result).map_err(|_| AirError::Invalid)?;
    let shader = envelope["wgsl"].as_str().ok_or(AirError::Invalid)?;
    assert!(shader.contains("v2 = air_exact_u32_to_f32(4294967295u);"));
    Ok(())
}

#[test]
fn boolean_null_constant_emits_false_without_becoming_an_integer() -> Result<()> {
    let types = [
        Type::Int(1),
        Type::Int(32),
        Type::Void,
        Type::Function {
            result: 2,
            params: vec![1, 1, 1],
        },
    ];
    let mut body = function(&[
        (1, &[3]),
        (11, &[1, 2, 1]),
        (10, &[]),
        (34, &[0, 1 << 15, 3, 5, 4, 3, 2]),
        (10, &[]),
    ]);
    body.children.push(Block {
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
    });
    let values = vec![
        Value::Barrier { signature: 3 },
        Value::Integer(2),
        Value::Integer(5),
        Value::Integer(1),
    ];
    let result = emit(&types, &[], &[], values, &body, [1; 3])?;
    let envelope: serde_json::Value = serde_json::from_slice(&result).map_err(|_| AirError::Invalid)?;
    let shader = envelope["wgsl"].as_str().ok_or(AirError::Invalid)?;
    assert!(shader.contains("if (false) {"));
    Ok(())
}

#[test]
fn boolean_null_rejects_integer_and_pointer_use_and_does_not_accept_unknown_constants() {
    let constant = |code, fields| Block {
        id: 11,
        records: vec![
            Record {
                code: 1,
                fields: vec![0],
                blob: vec![],
            },
            Record {
                code,
                fields,
                blob: vec![],
            },
        ],
        children: vec![],
    };
    let types = [
        Type::Int(1),
        Type::Int(32),
        Type::Float,
        Type::Function {
            result: 2,
            params: vec![1],
        },
    ];
    let mut call = function(&[(1, &[1]), (34, &[0, 1 << 15, 3, 2, 1]), (10, &[])]);
    call.children.push(constant(2, vec![]));
    assert!(matches!(
        emit(
            &types,
            &[],
            &[],
            vec![Value::UIntToFloat { signature: 3 }],
            &call,
            [1; 3]
        ),
        Err(AirError::Invalid)
    ));
    let mut pointer = function(&[(1, &[1]), (20, &[1, 1, 1, 0]), (10, &[])]);
    pointer.children.push(constant(2, vec![]));
    assert!(matches!(
        emit(&types, &[], &[], vec![], &pointer, [1; 3]),
        Err(AirError::Invalid)
    ));
    for (code, fields) in [(3, vec![]), (26, vec![]), (4, vec![2]), (2, vec![1])] {
        let mut body = function(&[(1, &[2]), (11, &[1, 1, 1]), (10, &[])]);
        body.children.push(constant(code, fields));
        assert!(emit(&types, &[], &[], vec![], &body, [1; 3]).is_err());
    }
}

#[test]
fn approved_fast_float_calls_keep_signatures_and_ssa_dependencies() -> Result<()> {
    let types = [
        Type::Float,
        Type::Function {
            result: 0,
            params: vec![0],
        },
        Type::Function {
            result: 0,
            params: vec![0, 0],
        },
        Type::Function {
            result: 0,
            params: vec![0, 0, 0],
        },
    ];
    let values = vec![
        Value::FastCos { signature: 1 },
        Value::FastFmin { signature: 2 },
        Value::FastClamp { signature: 3 },
        Value::Float(0x3f800000),
        Value::Float(0),
        Value::Float(0x40000000),
    ];
    assert!(matches!(values[0], Value::FastCos { signature: 1 }));
    assert!(matches!(values[1], Value::FastFmin { signature: 2 }));
    assert!(matches!(values[2], Value::FastClamp { signature: 3 }));
    let flags = (1 << 15) | (1 << 17);
    let body = function(&[
        (1, &[1]),
        (34, &[0, flags, 0xff, 1, 6, 3]),
        (34, &[0, flags, 0xff, 2, 6, 1, 2]),
        (34, &[0, flags, 0xff, 3, 6, 1, 4, 3]),
        (10, &[]),
    ]);
    let result = emit(&types, &[], &[], values, &body, [1; 3])?;
    let envelope: serde_json::Value = serde_json::from_slice(&result).map_err(|_| AirError::Invalid)?;
    let shader = envelope["wgsl"].as_str().ok_or(AirError::Invalid)?;
    assert!(shader.contains("v6 = air_fast_cos_f32("));
    assert!(shader.contains("v7 = air_fast_fmin_f32(v6,"));
    assert!(shader.contains("v8 = air_fast_clamp_f32(v7,"));
    for helper in ["air_fast_cos_f32", "air_fast_fmin_f32", "air_fast_clamp_f32"] {
        assert_eq!(shader.matches(&format!("fn {helper}(")).count(), 1);
    }
    Ok(())
}

#[test]
fn approved_fast_float_calls_reject_wrong_arity_parameter_and_return_types() {
    let compile = |callee, params: Vec<u64>, arguments: Vec<Value>, result| {
        let types = [Type::Float, Type::Function { result, params }, Type::Int(32)];
        let values = std::iter::once(callee).chain(arguments).collect::<Vec<_>>();
        let first = values.len() as u64;
        let mut call = vec![0, 1 << 15, 1, first];
        call.extend((1..first).rev());
        let body = function(&[(1, &[1]), (34, &call), (10, &[])]);
        emit(&types, &[], &[], values, &body, [1; 3])
    };
    for (callee, arity) in [
        (Value::FastCos { signature: 1 }, 1usize),
        (Value::FastFmin { signature: 1 }, 2),
        (Value::FastClamp { signature: 1 }, 3),
    ] {
        let wrong = if arity == 1 { 2 } else { arity - 1 };
        assert!(matches!(
            compile(callee.clone(), vec![0; wrong], vec![Value::Float(0); wrong], 0),
            Err(AirError::Invalid)
        ));
        assert!(matches!(
            compile(callee.clone(), vec![0; arity], vec![Value::Integer(0); arity], 0),
            Err(AirError::Invalid)
        ));
        assert!(matches!(
            compile(callee, vec![0; arity], vec![Value::Float(0); arity], 2),
            Err(AirError::Invalid)
        ));
    }
}

#[test]
fn approved_fast_sqrt_call_uses_the_guarded_composition_helper() -> Result<()> {
    let types = [
        Type::Float,
        Type::Function {
            result: 0,
            params: vec![0],
        },
    ];
    let values = vec![Value::FastSqrt { signature: 1 }, Value::Float(0x40800000)];
    assert!(matches!(values[0], Value::FastSqrt { signature: 1 }));
    let body = function(&[(1, &[1]), (34, &[0, (1 << 15) | (1 << 17), 0xff, 1, 2, 1]), (10, &[])]);
    let result = emit(&types, &[], &[], values, &body, [1; 3])?;
    let envelope: serde_json::Value = serde_json::from_slice(&result).map_err(|_| AirError::Invalid)?;
    let shader = envelope["wgsl"].as_str().ok_or(AirError::Invalid)?;
    assert!(shader.contains("v2 = air_fast_sqrt_f32(bitcast<f32>(1082130432u));"));
    assert_eq!(shader.matches("fn air_fast_sqrt_f32(").count(), 1);
    Ok(())
}

#[test]
fn exact_float_to_uint_call_emits_a_word_without_float_casts() -> Result<()> {
    let types = [
        Type::Float,
        Type::Int(32),
        Type::Function {
            result: 1,
            params: vec![0],
        },
    ];
    let values = vec![Value::FloatToUInt { signature: 2 }, Value::Float(0x3fc00000)];
    assert!(matches!(values[0], Value::FloatToUInt { signature: 2 }));
    let body = function(&[(1, &[1]), (34, &[0, 1 << 15, 2, 2, 1]), (10, &[])]);
    let result = emit(&types, &[], &[], values, &body, [1; 3])?;
    let envelope: serde_json::Value = serde_json::from_slice(&result).map_err(|_| AirError::Invalid)?;
    let shader = envelope["wgsl"].as_str().ok_or(AirError::Invalid)?;
    assert!(shader.contains("v2 = air_exact_f32_to_u32(bitcast<f32>(1069547520u));"));
    assert_eq!(shader.matches("fn air_exact_f32_to_u32(").count(), 1);
    Ok(())
}

#[test]
fn exact_float_to_uint_call_rejects_float_return_flags_and_wrong_signatures() {
    let types = [
        Type::Float,
        Type::Int(32),
        Type::Function {
            result: 1,
            params: vec![0],
        },
    ];
    let compile = |types: &[Type], callee, value, fields: &[u64]| {
        let body = function(&[(1, &[1]), (34, fields), (10, &[])]);
        emit(types, &[], &[], vec![callee, value], &body, [1; 3])
    };
    let declared = || Value::FloatToUInt { signature: 2 };
    assert!(matches!(
        compile(
            &types,
            declared(),
            Value::Float(0),
            &[0, (1 << 15) | (1 << 17), 0xff, 2, 2, 1]
        ),
        Err(AirError::Invalid)
    ));
    assert!(matches!(
        compile(&types, declared(), Value::Float(0), &[0, 1 << 15, 2, 2]),
        Err(AirError::Unsupported)
    ));
    assert!(matches!(
        compile(&types, Value::Other, Value::Float(0), &[0, 1 << 15, 2, 2, 1]),
        Err(AirError::Unsupported)
    ));
    let wrong_parameter = [
        Type::Float,
        Type::Int(32),
        Type::Function {
            result: 1,
            params: vec![1],
        },
    ];
    assert!(matches!(
        compile(&wrong_parameter, declared(), Value::Integer(0), &[0, 1 << 15, 2, 2, 1]),
        Err(AirError::Invalid)
    ));
}

#[test]
fn exact_calls_reject_malformed_flags_signatures_arity_and_unknown_callees() {
    let types = [
        Type::Float,
        Type::Int(32),
        Type::Function {
            result: 0,
            params: vec![1],
        },
    ];
    let flags = (1 << 15) | (1 << 17);
    let compile = |types: &[Type], callee, fields: &[u64]| {
        let body = function(&[(1, &[1]), (34, fields), (10, &[])]);
        emit(types, &[], &[], vec![callee, Value::Integer(1)], &body, [1; 3])
    };
    let declared = || Value::UIntToFloat { signature: 2 };
    assert!(matches!(
        compile(&types, declared(), &[0, flags, 0x100, 2, 2, 1]),
        Err(AirError::Unsupported)
    ));
    assert!(matches!(
        compile(&types, declared(), &[0, flags, 0, 2, 2, 1]),
        Err(AirError::Invalid)
    ));
    assert!(matches!(
        compile(&types, declared(), &[0, flags]),
        Err(AirError::Invalid)
    ));
    assert!(matches!(
        compile(&types, declared(), &[0, flags | (1 << 14), 1, 2, 2, 1]),
        Err(AirError::Unsupported)
    ));
    assert!(matches!(
        compile(&types, declared(), &[0, flags, 0xff, 2, 2]),
        Err(AirError::Unsupported)
    ));
    assert!(matches!(
        compile(&types, Value::Other, &[0, flags, 0xff, 2, 2, 1]),
        Err(AirError::Unsupported)
    ));
    assert!(matches!(
        compile(&types, Value::UIntToFloat { signature: 0 }, &[0, flags, 0xff, 2, 2, 1]),
        Err(AirError::Invalid)
    ));
    let wrong_parameter = [
        Type::Float,
        Type::Int(32),
        Type::Function {
            result: 0,
            params: vec![0],
        },
    ];
    assert!(matches!(
        compile(&wrong_parameter, declared(), &[0, flags, 0xff, 2, 2, 1]),
        Err(AirError::Invalid)
    ));
    let wrong_result = [
        Type::Float,
        Type::Int(32),
        Type::Function {
            result: 1,
            params: vec![1],
        },
    ];
    assert!(matches!(
        compile(&wrong_result, declared(), &[0, flags, 0xff, 2, 2, 1]),
        Err(AirError::Invalid)
    ));
}
