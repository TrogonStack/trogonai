use serde_json::json;
use trogon_sandbox_contract::{
    CapabilitySupport, DeviceCapability, DeviceCapabilityError, DeviceModel, DevicePlatform, DevicePlatformCapability,
    DevicePlatformCapabilityError, DeviceRuntime,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn platform() -> Result<DevicePlatformCapability, Box<dyn std::error::Error>> {
    Ok(DevicePlatformCapability::new(
        DevicePlatform::Ios,
        vec![DeviceRuntime::new("18.0")?],
        vec![DeviceModel::new("iPhone")?],
    )?)
}

#[test]
fn default_capability_declares_no_device_support() {
    let capability = DeviceCapability::default();

    assert!(!capability.is_supported());
    assert!(capability.platforms().is_empty());
    assert_eq!(capability.max_concurrent_devices, 0);
}

#[test]
fn bounds_and_duplicate_platforms_are_rejected_on_construction_and_deserialization() -> TestResult {
    let entry = platform()?;
    let runtime = DeviceRuntime::new("18.0")?;
    let model = DeviceModel::new("iPhone")?;
    let too_many_runtimes = (0..=DevicePlatformCapability::MAX_RUNTIMES)
        .map(|_| DeviceRuntime::new("18.0"))
        .collect::<Result<Vec<_>, _>>()?;
    assert!(matches!(
        DevicePlatformCapability::new(DevicePlatform::Ios, too_many_runtimes, Vec::new()),
        Err(DevicePlatformCapabilityError::TooManyRuntimes { .. })
    ));
    assert!(matches!(
        DeviceCapability::new(
            vec![entry.clone(), entry],
            CapabilitySupport::Unsupported,
            CapabilitySupport::Unsupported,
            CapabilitySupport::Unsupported,
            1,
        ),
        Err(DeviceCapabilityError::DuplicatePlatform(DevicePlatform::Ios))
    ));
    assert!(matches!(
        DevicePlatformCapability::new(
            DevicePlatform::Ios,
            vec![runtime.clone(), runtime.clone()],
            Vec::new(),
        ),
        Err(DevicePlatformCapabilityError::DuplicateRuntime(value)) if value == runtime
    ));
    assert!(matches!(
        DevicePlatformCapability::new(
            DevicePlatform::Ios,
            Vec::new(),
            vec![model.clone(), model.clone()],
        ),
        Err(DevicePlatformCapabilityError::DuplicateModel(value)) if value == model
    ));

    let too_many_models = (0..=DevicePlatformCapability::MAX_MODELS)
        .map(|_| DeviceModel::new("iPhone"))
        .collect::<Result<Vec<_>, _>>()?;
    let model_json = json!({"platform": "ios", "runtimes": [], "models": too_many_models});
    assert!(serde_json::from_value::<DevicePlatformCapability>(model_json).is_err());
    let runtime_json = json!({
        "platform": "ios",
        "runtimes": (0..=DevicePlatformCapability::MAX_RUNTIMES)
            .map(|_| "18.0")
            .collect::<Vec<_>>(),
        "models": []
    });
    assert!(serde_json::from_value::<DevicePlatformCapability>(runtime_json).is_err());
    let duplicate_runtime_json = json!({
        "platform": "ios",
        "runtimes": ["18.0", "18.0"],
        "models": []
    });
    assert!(serde_json::from_value::<DevicePlatformCapability>(duplicate_runtime_json).is_err());
    let duplicate_model_json = json!({
        "platform": "ios",
        "runtimes": [],
        "models": ["iPhone", "iPhone"]
    });
    assert!(serde_json::from_value::<DevicePlatformCapability>(duplicate_model_json).is_err());
    let duplicate_json = json!({
        "platforms": [
            {"platform": "ios", "runtimes": [], "models": []},
            {"platform": "ios", "runtimes": [], "models": []}
        ],
        "supports_screen_stream": false,
        "supports_recording": false,
        "supports_vendor_viewer": false,
        "max_concurrent_devices": 1
    });
    assert!(serde_json::from_value::<DeviceCapability>(duplicate_json).is_err());
    Ok(())
}
