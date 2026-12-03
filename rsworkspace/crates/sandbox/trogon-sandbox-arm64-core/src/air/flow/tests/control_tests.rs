use super::config::ShaderOutputConfig;
use super::*;
use crate::air::buffer_address_space::BufferAddressSpace;
use trogon_std::env::SystemEnv;

fn triangle_fixture(through: TriangleArm) -> Result<Vec<u8>> {
    let types = [
        Type::Int(32),
        Type::Void,
        Type::Function {
            result: 1,
            params: vec![0, 0, 0],
        },
        Type::Pointer { element: 0, space: 1 },
    ];
    let values = vec![
        Value::Barrier { signature: 2 },
        Value::Integer(2),
        Value::Integer(5),
        Value::Integer(1),
        Value::Coordinate(crate::air::ir::Coordinate::Local, 1),
        Value::Integer(0),
        Value::Integer(7),
    ];
    let targets = match through {
        TriangleArm::Yes => [1, 2, 1],
        TriangleArm::No => [2, 1, 1],
    };
    let body = function(&[
        (1, &[3]),
        (28, &[4, 3, 32]),
        (11, &targets),
        (2, &[3, 4, 0]),
        (11, &[2]),
        (16, &[0, 10, 0, 2, 1]),
        (34, &[0, 1 << 15, 2, 11, 10, 9, 8]),
        (43, &[0, 0, 4, 7]),
        (44, &[1, 2, 3, 0]),
        (10, &[]),
    ]);
    let args = [Argument::Buffer {
        binding: 0,
        read_only: false,
        scalar: Scalar::U32,
        address_space: Some(crate::air::buffer_address_space::BufferAddressSpace::Device),
    }];
    emit(&types, &args, &[3], values, &body, [32, 1, 1])
}

#[test]
fn local_triangle_reconverges_before_barrier_and_copies_selected_phi_values() -> Result<()> {
    let result = triangle_fixture(TriangleArm::Yes)?;
    let envelope: serde_json::Value = serde_json::from_slice(&result).map_err(|_| AirError::Invalid)?;
    let shader = envelope["wgsl"].as_str().ok_or(AirError::Invalid)?;
    assert!(!shader.contains("case 1u:"));
    let entry = shader.split("case 0u: {").nth(1).ok_or(AirError::Invalid)?;
    let entry = entry.split("case 2u:").next().ok_or(AirError::Invalid)?;
    assert!(entry.contains("v9 = (7u + 0u);"));
    assert!(entry.contains("let edge10 = v9;"));
    assert!(entry.contains("let edge10 = 0u;"));
    assert_eq!(entry.matches("block_id = 2u;").count(), 1);
    assert_eq!(entry.matches("continue;").count(), 1);
    assert!(shader.contains("workgroupBarrier();"));
    if let Some(path) = ShaderOutputConfig::from_env(&SystemEnv).triangle {
        std::fs::write(path, &result).map_err(|_| AirError::Invalid)?;
    }
    Ok(())
}

#[test]
fn reverse_triangle_orientation_keeps_direct_and_absorbed_phi_edges_distinct() -> Result<()> {
    let result = triangle_fixture(TriangleArm::No)?;
    let envelope: serde_json::Value = serde_json::from_slice(&result).map_err(|_| AirError::Invalid)?;
    let shader = envelope["wgsl"].as_str().ok_or(AirError::Invalid)?;
    let entry = shader.split("case 0u: {").nth(1).ok_or(AirError::Invalid)?;
    let entry = entry.split("case 2u:").next().ok_or(AirError::Invalid)?;
    let (yes, no) = entry.split_once("} else {").ok_or(AirError::Invalid)?;
    assert!(yes.contains("let edge10 = 0u;"));
    assert!(no.contains("let edge10 = v9;"));
    assert!(!shader.contains("case 1u:"));
    if let Some(path) = ShaderOutputConfig::from_env(&SystemEnv).reverse_triangle {
        std::fs::write(path, &result).map_err(|_| AirError::Invalid)?;
    }
    Ok(())
}

#[test]
fn chained_triangles_keep_the_shared_join_as_a_dispatch_case() -> Result<()> {
    let types = [
        Type::Int(32),
        Type::Void,
        Type::Function {
            result: 1,
            params: vec![0, 0, 0],
        },
        Type::Pointer { element: 0, space: 1 },
    ];
    let values = vec![
        Value::Barrier { signature: 2 },
        Value::Integer(2),
        Value::Integer(5),
        Value::Integer(1),
        Value::Coordinate(crate::air::ir::Coordinate::Local, 1),
        Value::Integer(0),
        Value::Integer(7),
    ];
    let body = function(&[
        (1, &[5]),
        (28, &[4, 3, 32]),
        (11, &[1, 2, 1]),
        (2, &[3, 4, 0]),
        (11, &[2]),
        (16, &[0, 10, 0, 2, 1]),
        (28, &[7, 8, 32]),
        (11, &[3, 4, 1]),
        (2, &[6, 2, 0]),
        (11, &[4]),
        (16, &[0, 6, 2, 2, 3]),
        (34, &[0, 1 << 15, 2, 14, 13, 12, 11]),
        (43, &[0, 0, 7, 10]),
        (44, &[1, 2, 3, 0]),
        (10, &[]),
    ]);
    let args = [Argument::Buffer {
        binding: 0,
        read_only: false,
        scalar: Scalar::U32,
        address_space: Some(crate::air::buffer_address_space::BufferAddressSpace::Device),
    }];
    let result = emit(&types, &args, &[3], values, &body, [32, 1, 1])?;
    let envelope: serde_json::Value = serde_json::from_slice(&result).map_err(|_| AirError::Invalid)?;
    let shader = envelope["wgsl"].as_str().ok_or(AirError::Invalid)?;
    assert!(shader.contains("case 2u:"));
    assert!(!shader.contains("case 1u:"));
    assert!(!shader.contains("case 3u:"));
    assert_eq!(shader.matches("workgroupBarrier();").count(), 1);
    if let Some(path) = ShaderOutputConfig::from_env(&SystemEnv).chain {
        std::fs::write(path, &result).map_err(|_| AirError::Invalid)?;
    }
    Ok(())
}

#[test]
fn ineligible_triangles_keep_varying_rejection_and_uniform_fallback() {
    let types = [
        Type::Int(32),
        Type::Void,
        Type::Function {
            result: 1,
            params: vec![0, 0, 0],
        },
    ];
    let compile = |coordinate, body: &Block| {
        emit(
            &types,
            &[],
            &[],
            vec![
                Value::Barrier { signature: 2 },
                Value::Integer(2),
                Value::Integer(5),
                Value::Integer(1),
                Value::Coordinate(coordinate, 1),
                Value::Integer(0),
                Value::Integer(7),
            ],
            body,
            [32, 1, 1],
        )
    };
    let barrier_arm = function(&[
        (1, &[3]),
        (28, &[3, 2, 32]),
        (11, &[1, 2, 1]),
        (34, &[0, 1 << 15, 2, 8, 7, 6, 5]),
        (11, &[2]),
        (10, &[]),
    ]);
    let return_arm = function(&[
        (1, &[3]),
        (28, &[3, 2, 32]),
        (11, &[1, 2, 1]),
        (10, &[]),
        (34, &[0, 1 << 15, 2, 8, 7, 6, 5]),
        (10, &[]),
    ]);
    let cycle_arm = function(&[
        (1, &[3]),
        (28, &[3, 2, 32]),
        (11, &[1, 2, 1]),
        (11, &[1]),
        (34, &[0, 1 << 15, 2, 8, 7, 6, 5]),
        (10, &[]),
    ]);
    let escaping_arm = function(&[
        (1, &[4]),
        (28, &[3, 2, 32]),
        (11, &[1, 2, 1]),
        (11, &[3]),
        (34, &[0, 1 << 15, 2, 8, 7, 6, 5]),
        (11, &[3]),
        (10, &[]),
    ]);
    let branching_arm = function(&[
        (1, &[4]),
        (28, &[3, 2, 32]),
        (11, &[1, 2, 1]),
        (11, &[2, 3, 1]),
        (34, &[0, 1 << 15, 2, 8, 7, 6, 5]),
        (11, &[3]),
        (10, &[]),
    ]);
    let side_entry = function(&[
        (1, &[4]),
        (28, &[3, 2, 32]),
        (11, &[1, 2, 1]),
        (11, &[2]),
        (34, &[0, 1 << 15, 2, 8, 7, 6, 5]),
        (11, &[1, 3, 1]),
        (10, &[]),
    ]);
    let join_is_entry = function(&[
        (1, &[3]),
        (11, &[1]),
        (34, &[0, 1 << 15, 2, 7, 6, 5, 4]),
        (28, &[3, 2, 32]),
        (11, &[2, 1, 1]),
        (11, &[1]),
    ]);
    for (name, body) in [
        ("barrier arm", &barrier_arm),
        ("return arm", &return_arm),
        ("cycle arm", &cycle_arm),
        ("escaping arm", &escaping_arm),
        ("branching arm", &branching_arm),
        ("side entry", &side_entry),
        ("join is entry", &join_is_entry),
    ] {
        assert!(
            matches!(
                compile(crate::air::ir::Coordinate::Local, body),
                Err(AirError::Unsupported)
            ),
            "{name}"
        );
    }
    assert!(compile(crate::air::ir::Coordinate::Group, &barrier_arm).is_ok());
    assert!(compile(crate::air::ir::Coordinate::Group, &return_arm).is_ok());
    assert!(compile(crate::air::ir::Coordinate::Group, &join_is_entry).is_ok());
}

#[test]
fn triangle_selected_phi_cannot_hide_varying_control_of_a_later_barrier() {
    let types = [
        Type::Int(32),
        Type::Void,
        Type::Function {
            result: 1,
            params: vec![0, 0, 0],
        },
    ];
    let values = vec![
        Value::Barrier { signature: 2 },
        Value::Integer(2),
        Value::Integer(5),
        Value::Integer(1),
        Value::Coordinate(crate::air::ir::Coordinate::Local, 1),
        Value::Integer(0),
        Value::Integer(7),
    ];
    let body = function(&[
        (1, &[5]),
        (28, &[3, 2, 32]),
        (11, &[1, 2, 1]),
        (11, &[2]),
        (16, &[0, 6, 0, 10, 1]),
        (28, &[1, 4, 32]),
        (11, &[3, 4, 1]),
        (34, &[0, 1 << 15, 2, 10, 9, 8, 7]),
        (11, &[4]),
        (10, &[]),
    ]);
    assert!(matches!(
        emit(&types, &[], &[], values, &body, [16, 16, 1]),
        Err(AirError::Unsupported)
    ));
}

#[test]
fn constant_space_uniform_loads_control_barriers_without_promoting_device_or_varying_loads() {
    let compile = |space, read_only, metadata_space, body: &Block| {
        let types = [
            Type::Int(32),
            Type::Void,
            Type::Function {
                result: 1,
                params: vec![0, 0, 0],
            },
            Type::Pointer { element: 0, space },
        ];
        emit(
            &types,
            &[
                Argument::Buffer {
                    binding: 0,
                    read_only,
                    scalar: Scalar::U32,
                    address_space: Some(metadata_space),
                },
                Argument::Position {
                    coordinate: crate::air::ir::Coordinate::Local,
                    lanes: 1,
                },
            ],
            &[3, 0],
            vec![
                Value::Barrier { signature: 2 },
                Value::Integer(2),
                Value::Integer(5),
                Value::Integer(1),
            ],
            body,
            [16, 16, 1],
        )
    };
    let uniform = function(&[
        (1, &[3]),
        (20, &[2, 0, 3, 0]),
        (28, &[1, 6, 32]),
        (11, &[1, 2, 1]),
        (34, &[0, 1 << 15, 2, 8, 7, 6, 5]),
        (11, &[2]),
        (10, &[]),
    ]);
    assert_eq!(
        compile(2, true, BufferAddressSpace::Constant, &uniform).map(|_| ()),
        Ok(())
    );
    assert!(matches!(
        compile(1, true, BufferAddressSpace::Device, &uniform),
        Err(AirError::Unsupported)
    ));
    assert!(matches!(
        compile(1, false, BufferAddressSpace::Device, &uniform),
        Err(AirError::Unsupported)
    ));
    assert!(matches!(
        compile(2, false, BufferAddressSpace::Constant, &uniform),
        Err(AirError::Invalid)
    ));
    assert!(matches!(
        compile(2, true, BufferAddressSpace::Device, &uniform),
        Err(AirError::Invalid)
    ));
    let varying_index = function(&[
        (1, &[3]),
        (43, &[0, 0, 2, 1]),
        (20, &[1, 0, 3, 0]),
        (28, &[1, 7, 32]),
        (11, &[1, 2, 1]),
        (34, &[0, 1 << 15, 2, 9, 8, 7, 6]),
        (11, &[2]),
        (10, &[]),
    ]);
    assert!(matches!(
        compile(2, true, BufferAddressSpace::Constant, &varying_index),
        Err(AirError::Unsupported)
    ));
}

#[test]
fn exact_call_dependencies_preserve_barrier_uniformity() {
    let types = [
        Type::Int(32),
        Type::Float,
        Type::Void,
        Type::Function {
            result: 1,
            params: vec![0],
        },
        Type::Function {
            result: 2,
            params: vec![0, 0, 0],
        },
    ];
    let compile = |coordinate| {
        let values = vec![
            Value::UIntToFloat { signature: 3 },
            Value::Barrier { signature: 4 },
            Value::Coordinate(coordinate, 1),
            Value::Float(0),
            Value::Integer(2),
            Value::Integer(5),
            Value::Integer(1),
        ];
        let body = function(&[
            (1, &[3]),
            (34, &[0, (1 << 15) | (1 << 17), 0xff, 3, 7, 5]),
            (28, &[1, 5, 1]),
            (11, &[1, 2, 1]),
            (34, &[0, 1 << 15, 4, 8, 5, 4, 3]),
            (11, &[2]),
            (10, &[]),
        ]);
        emit(&types, &[], &[], values, &body, [16, 16, 1])
    };
    assert!(compile(crate::air::ir::Coordinate::Group).is_ok());
    assert!(matches!(
        compile(crate::air::ir::Coordinate::Local),
        Err(AirError::Unsupported)
    ));
}

#[test]
fn floating_phi_fast_math_tail_preserves_the_incoming_value() -> Result<()> {
    let body = function(&[(1, &[2]), (11, &[1]), (16, &[0, 2, 0, 0xff]), (10, &[])]);
    let result = emit(&[Type::Float], &[], &[], vec![Value::Float(0)], &body, [1; 3])?;
    let envelope: serde_json::Value = serde_json::from_slice(&result).map_err(|_| AirError::Invalid)?;
    let shader = envelope["wgsl"].as_str().ok_or(AirError::Invalid)?;
    assert!(shader.contains("let edge1 = bitcast<f32>(0u);"));
    assert!(!shader.contains("fn air_exact_fma_f32("));
    Ok(())
}
