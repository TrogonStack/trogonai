use super::*;
use crate::air::ir::Coordinate;

#[test]
fn phi_fast_math_tail_rejects_non_float_unknown_flags_and_missing_incoming_values() {
    let body = |fields: &[u64]| function(&[(1, &[2]), (11, &[1]), (16, fields), (10, &[])]);
    assert!(matches!(
        emit(
            &[Type::Int(32)],
            &[],
            &[],
            vec![Value::Integer(0)],
            &body(&[0, 2, 0, 1]),
            [1; 3]
        ),
        Err(AirError::Invalid)
    ));
    assert!(matches!(
        emit(
            &[Type::Float],
            &[],
            &[],
            vec![Value::Float(0)],
            &body(&[0, 2, 0, 0x100]),
            [1; 3]
        ),
        Err(AirError::Unsupported)
    ));
    assert!(matches!(
        emit(
            &[Type::Float],
            &[],
            &[],
            vec![Value::Float(0)],
            &body(&[0, 0xff]),
            [1; 3]
        ),
        Err(AirError::Invalid)
    ));
}

#[test]
fn wrapped_phi_forward_reference_preserves_backedge_values() -> Result<()> {
    let forward = u64::from(u32::MAX) << 1;
    let body = function(&[
        (1, &[3]),
        (11, &[1]),
        (16, &[0, 6, 0, forward, 1]),
        (16, &[0, 6, 0, 2, 1]),
        (28, &[2, 1, 32]),
        (11, &[2, 1, 1]),
        (10, &[]),
    ]);
    let values = vec![Value::Integer(3), Value::Integer(7), Value::Integer(0)];
    let result = emit(&[Type::Int(32)], &[], &[], values, &body, [1; 3])?;
    let envelope: serde_json::Value = serde_json::from_slice(&result).map_err(|_| AirError::Invalid)?;
    let shader = envelope["wgsl"].as_str().ok_or(AirError::Invalid)?;
    assert!(shader.contains("let edge3 = v4;\nlet edge4 = v3;\nv3 = edge3;\nv4 = edge4;"));
    if let Ok(first) = usize::try_from(u64::from(u32::MAX) + 1) {
        assert!(matches!(
            Graph::read(&[Type::Int(32)], &body, first),
            Err(AirError::Limit)
        ));
    }
    Ok(())
}

#[test]
fn backedge_phi_swap_reads_old_values_before_writing_either_destination() -> Result<()> {
    let body = function(&[
        (1, &[3]),
        (11, &[1]),
        (16, &[0, 6, 0, 3, 1]),
        (16, &[0, 6, 0, 2, 1]),
        (28, &[2, 1, 32]),
        (11, &[2, 1, 1]),
        (10, &[]),
    ]);
    let values = vec![Value::Integer(3), Value::Integer(7), Value::Integer(0)];
    let result = emit(&[Type::Int(32)], &[], &[], values, &body, [1; 3])?;
    let envelope: serde_json::Value = serde_json::from_slice(&result).map_err(|_| AirError::Invalid)?;
    let shader = envelope["wgsl"].as_str().ok_or(AirError::Invalid)?;
    assert!(shader.contains("let edge3 = v4;\nlet edge4 = v3;\nv3 = edge3;\nv4 = edge4;"));
    assert!(shader.contains("let edge3 = 3u;\nlet edge4 = 7u;"));
    Ok(())
}

#[test]
fn tiled_barriers_require_a_uniform_branch_and_workgroup_memory_scope() {
    let types = [
        Type::Int(32),
        Type::Void,
        Type::Function {
            result: 1,
            params: vec![0, 0, 0],
        },
    ];
    let body = function(&[
        (1, &[3]),
        (28, &[1, 2, 32]),
        (11, &[1, 2, 1]),
        (34, &[0, 32768, 2, 6, 5, 4, 3]),
        (11, &[2]),
        (10, &[]),
    ]);
    let compile = |coordinate, flags| {
        let values = vec![
            Value::Barrier { signature: 2 },
            Value::Integer(flags),
            Value::Integer(5),
            Value::Integer(1),
            Value::Coordinate(coordinate, 1),
        ];
        emit(&types, &[], &[], values, &body, [16, 16, 1])
    };
    assert!(compile(Coordinate::Group, 2).is_ok());
    assert_eq!(compile(Coordinate::Local, 2), Err(AirError::Unsupported));
    assert_eq!(compile(Coordinate::Global, 2), Err(AirError::Unsupported));
    assert_eq!(compile(Coordinate::Group, 1), Err(AirError::Unsupported));
}

#[test]
fn shared_array_layout_bounds_the_total_and_rejects_recursive_types() {
    let types = [
        Type::Float,
        Type::Array { length: 16, element: 0 },
        Type::Array { length: 16, element: 1 },
        Type::Array {
            length: u64::from(u32::MAX),
            element: 2,
        },
        Type::Array { length: 1, element: 4 },
    ];
    assert_eq!(array_layout(&types, 2), Ok((Scalar::F32, 256)));
    assert_eq!(array_layout(&types, 3), Err(AirError::Limit));
    assert_eq!(array_layout(&types, 4), Err(AirError::Limit));
}

#[test]
fn rejects_an_ssa_value_defined_on_only_one_incoming_path() {
    let body = function(&[
        (1, &[4]),
        (11, &[1, 2, 1]),
        (2, &[1, 1, 0]),
        (11, &[3]),
        (11, &[3]),
        (2, &[1, 2, 0]),
        (10, &[]),
    ]);
    let result = emit(&[Type::Int(32)], &[], &[], vec![Value::Integer(1)], &body, [1; 3]);
    assert!(matches!(result, Err(AirError::Invalid)));
}

#[test]
fn phi_requires_one_value_for_each_actual_predecessor() {
    let body = function(&[(1, &[2]), (11, &[1]), (16, &[0, 2, 1]), (10, &[])]);
    let result = emit(&[Type::Int(32)], &[], &[], vec![Value::Integer(3)], &body, [1; 3]);
    assert!(matches!(result, Err(AirError::Invalid)));
}

#[test]
fn parameter_metadata_must_match_the_llvm_pointer_and_grid_types() {
    let body = function(&[(1, &[1]), (10, &[])]);
    let types = [
        Type::Int(32),
        Type::Float,
        Type::Pointer { element: 1, space: 1 },
        Type::Vector { element: 0, lanes: 2 },
        Type::Pointer { element: 0, space: 2 },
    ];
    let writable_uint = Argument::Buffer {
        binding: 3,
        read_only: false,
        scalar: Scalar::U32,
        address_space: None,
    };
    let buffer = emit(&types, &[writable_uint], &[2], vec![], &body, [1; 3]);
    assert!(matches!(buffer, Err(AirError::Invalid)));
    let constant = emit(&types, &[writable_uint], &[4], vec![], &body, [1; 3]);
    assert!(matches!(constant, Err(AirError::Invalid)));
    let grid = emit(
        &types,
        &[Argument::Position {
            coordinate: crate::air::ir::Coordinate::Global,
            lanes: 3,
        }],
        &[3],
        vec![],
        &body,
        [1; 3],
    );
    assert!(matches!(grid, Err(AirError::Invalid)));
}

#[test]
fn read_only_binding_refuses_a_store_even_in_straight_line_code() {
    let body = function(&[(1, &[1]), (44, &[1, 2, 3, 0]), (10, &[])]);
    let types = [Type::Int(32), Type::Pointer { element: 0, space: 1 }];
    let arg = Argument::Buffer {
        binding: 4,
        read_only: true,
        scalar: Scalar::U32,
        address_space: None,
    };
    let result = emit(&types, &[arg], &[1], vec![Value::Integer(1)], &body, [1; 3]);
    assert!(matches!(result, Err(AirError::Invalid)));
}

#[test]
fn entry_layout_contains_only_referenced_storage_bindings() -> Result<()> {
    let body = function(&[(1, &[1]), (20, &[2, 0, 3, 0]), (10, &[])]);
    let types = [Type::Int(32), Type::Pointer { element: 0, space: 1 }];
    let args = [4, 7].map(|binding| Argument::Buffer {
        binding,
        read_only: true,
        scalar: Scalar::U32,
        address_space: None,
    });
    let result = emit(&types, &args, &[1, 1], vec![], &body, [1; 3])?;
    let envelope: serde_json::Value = serde_json::from_slice(&result).map_err(|_| AirError::Invalid)?;
    assert_eq!(
        envelope["bindings"],
        serde_json::json!([{"group":0, "binding":4, "readOnly":true}])
    );
    let shader = envelope["wgsl"].as_str().ok_or(AirError::Invalid)?;
    assert!(shader.contains("@binding(4)"));
    assert!(!shader.contains("@binding(7)"));
    Ok(())
}

#[test]
fn shader_envelope_preserves_json_field_names_and_order() -> Result<()> {
    let envelope = ShaderEnvelope {
        wgsl: String::from("shader\n"),
        entry_point: "main",
        bindings: vec![ShaderBinding {
            group: 0,
            binding: 4,
            read_only: true,
        }],
    };
    let bytes = serde_json::to_vec(&envelope).map_err(|_| AirError::Invalid)?;
    assert_eq!(
        bytes,
        br#"{"wgsl":"shader\n","entryPoint":"main","bindings":[{"group":0,"binding":4,"readOnly":true}]}"#
    );
    Ok(())
}
