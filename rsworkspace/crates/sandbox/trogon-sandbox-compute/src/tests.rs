#[cfg(unix)]
use std::os::unix::ffi::OsStringExt as _;

use std::ffi::OsString;
use trogon_std::env::{ReadEnv, SystemEnv};
use wgpu::Backends;

use super::*;

#[test]
fn explicit_native_backend_selection_never_widens_or_accepts_unsupported_backends() -> Result<(), DeviceError> {
    let native = Backends::METAL | Backends::VULKAN | Backends::DX12;
    assert_eq!(selected_backends(None, native)?, native);
    assert_eq!(selected_backends(None, Backends::VULKAN)?, Backends::VULKAN);
    for name in ["dx12", " d3d12 ", "VULKAN", "vk", "metal", "mtl", "dx12, vulkan"] {
        let configured = Backends::from_comma_list(name);
        assert_eq!(selected_backends(Some(configured), native)?, configured);
    }
    for configured in [
        Backends::empty(),
        Backends::GL,
        Backends::NOOP,
        Backends::BROWSER_WEBGPU,
        Backends::DX12 | Backends::GL,
    ] {
        assert!(matches!(
            selected_backends(Some(configured), Backends::all()),
            Err(DeviceError::UnsupportedBackends)
        ));
    }
    assert!(matches!(
        selected_backends(Some(Backends::DX12), Backends::VULKAN),
        Err(DeviceError::Unavailable)
    ));
    assert!(selected_backends(None, Backends::empty()).is_err());
    Ok(())
}

fn fixture_limits() -> Limits {
    Limits {
        max_buffer_bytes: MAX_BUFFER_BYTES,
        max_bindings: 8,
        max_workgroups_per_dimension: 65535,
        workgroup_size: [256, 256, 64],
        max_invocations: 256,
        workgroup_storage_bytes: 16 << 10,
        min_storage_offset_alignment: 256,
    }
}

#[test]
fn rejects_over_budget_dispatches_before_gpu_submission() {
    let limits = fixture_limits();
    let mut allocated = 0;
    assert!(
        limits
            .reserve_binding(&mut allocated, MAX_BUFFER_BYTES as usize, false)
            .is_ok()
    );
    assert_eq!(allocated, MAX_DISPATCH_BYTES);
    assert!(limits.reserve_binding(&mut allocated, 1, true).is_err());
    assert_eq!(allocated, MAX_DISPATCH_BYTES);
    for groups in [[0, 1, 1], [65536, 1, 1], [256, 256, 2]] {
        assert!(validate_dispatch(limits, &[], groups).is_err());
    }
    let binding = || Binding {
        index: 3,
        read_only: true,
        bytes: vec![0; 4],
    };
    assert!(validate_dispatch(limits, &[binding(), binding()], [1, 1, 1]).is_err());
    assert!(
        shader::parse(
            "var<private> p: array<u32,32768>; @compute @workgroup_size(1) fn test() { p[0]=1u; }",
            "test",
            limits
        )
        .is_err()
    );
    assert!(shader::parse("@compute @workgroup_size(255,255,255) fn test() {}", "test", limits).is_err());
}

#[test]
#[ignore = "requires a hardware Metal, Vulkan or DX12 compute adapter"]
fn native_adapter_computes_known_answers_and_preserves_read_only_bindings() -> Result<(), DeviceError> {
    let device = Device::open()?;
    eprintln!(
        "native compute test: {} ({:?}, {:?})",
        device.adapter.name, device.adapter.backend, device.adapter.device_type
    );
    let source = r#"
@group(0) @binding(3) var<storage, read> input: array<u32>;
@group(0) @binding(1) var<storage, read_write> output: array<u32>;
@compute @workgroup_size(64)
fn transform(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    output[i] = input[i] * 3u + i;
}"#;
    let input: Vec<_> = (0..4096_u32).flat_map(|i| (5 * i + 17).to_le_bytes()).collect();
    let mut bindings = [
        Binding {
            index: 3,
            read_only: true,
            bytes: input.clone(),
        },
        Binding {
            index: 1,
            read_only: true,
            bytes: vec![0; input.len()],
        },
    ];
    assert!(device.run(source, "transform", &mut bindings, [64, 1, 1]).is_err());
    assert!(bindings[1].bytes.iter().all(|byte| *byte == 0));
    bindings[1].read_only = false;
    device.run(source, "transform", &mut bindings, [64, 1, 1])?;
    assert_eq!(bindings[0].bytes, input);
    let expected: Vec<_> = (0..4096_u32).flat_map(|i| (16 * i + 51).to_le_bytes()).collect();
    assert_eq!(bindings[1].bytes, expected);
    Ok(())
}

#[test]
#[ignore = "requires exact translated tiled firmware WGSL and a native hardware compute adapter"]
fn native_adapter_executes_exact_tiled_firmware_shader() -> Result<(), Box<dyn std::error::Error>> {
    let path = tiled_firmware_path(&SystemEnv).ok_or("missing translated tiled firmware WGSL")?;
    let shader = std::fs::read_to_string(path)?;
    let device = Device::open()?;
    eprintln!(
        "tiled firmware compute test: {} ({:?}, {:?})",
        device.adapter.name, device.adapter.backend, device.adapter.device_type
    );
    let mut left = vec![0u8; 4096 * 4];
    for row in 0..64 {
        let offset = (row * 64 + (row + 1) % 64) * 4;
        left[offset..offset + 4].copy_from_slice(&0x3f80_0000u32.to_le_bytes());
    }
    let right = (0..4096u32)
        .flat_map(|index| (0x3f80_0000 | index).to_le_bytes())
        .collect::<Vec<_>>();
    let mut bindings = [
        Binding {
            index: 0,
            read_only: true,
            bytes: left.clone(),
        },
        Binding {
            index: 1,
            read_only: true,
            bytes: right.clone(),
        },
        Binding {
            index: 2,
            read_only: false,
            bytes: vec![0; 4096 * 4],
        },
    ];
    device.run(&shader, "main", &mut bindings, [4, 4, 1])?;
    assert_eq!(bindings[0].bytes, left);
    assert_eq!(bindings[1].bytes, right);
    for (index, bytes) in bindings[2].bytes.as_chunks::<4>().0.iter().enumerate() {
        let actual = u32::from_le_bytes(*bytes);
        let expected = 0x3f80_0000 | ((index as u32 + 64) & 4095);
        assert_eq!(
            actual, expected,
            "tiled output index={index}, actual={actual:#010x}, expected={expected:#010x}"
        );
    }
    Ok(())
}

fn tiled_firmware_path(environment: &impl ReadEnv) -> Option<OsString> {
    environment.var_os("SANDBOX_COMPUTE_TILED_WGSL")
}

struct FixtureEnvironment(Option<OsString>);
impl ReadEnv for FixtureEnvironment {
    fn var(&self, key: &str) -> Result<String, std::env::VarError> {
        self.var_os(key)
            .ok_or(std::env::VarError::NotPresent)?
            .into_string()
            .map_err(std::env::VarError::NotUnicode)
    }
    fn var_os(&self, key: &str) -> Option<OsString> {
        assert_eq!(key, "SANDBOX_COMPUTE_TILED_WGSL");
        self.0.clone()
    }
}

#[test]
fn firmware_fixture_environment_keeps_missing_empty_and_non_unicode_paths_distinct() {
    for path in [None, Some(OsString::new()), Some(OsString::from("firmware.wgsl"))] {
        assert_eq!(tiled_firmware_path(&FixtureEnvironment(path.clone())), path);
    }
    #[cfg(unix)]
    {
        let path = OsString::from_vec(b"firmware-\xff.wgsl".to_vec());
        assert_eq!(tiled_firmware_path(&FixtureEnvironment(Some(path.clone()))), Some(path));
    }
}

#[test]
#[ignore = "requires a hardware Metal, Vulkan or DX12 compute adapter"]
fn native_adapter_delivers_every_mapping_callback_before_any_result_is_consumed() -> Result<(), DeviceError> {
    let device = Device::open()?;
    let count = device.limits().max_bindings;
    let mut source = (0..count)
        .map(|index| format!("@group(0) @binding({index}) var<storage, read_write> output{index}: array<u32>;\n"))
        .collect::<String>();
    source.push_str("@compute @workgroup_size(1) fn complete() {\n");
    for index in 0..count {
        source.push_str(&format!("output{index}[0] = {}u;\n", index + 1));
    }
    source.push('}');
    let mut bindings = (0..count)
        .map(|index| Binding {
            index,
            read_only: false,
            bytes: vec![0; 4],
        })
        .collect::<Vec<_>>();
    device.run(&source, "complete", &mut bindings, [1, 1, 1])?;
    for (index, binding) in bindings.iter().enumerate() {
        assert_eq!(binding.bytes, (index as u32 + 1).to_le_bytes());
    }
    Ok(())
}
