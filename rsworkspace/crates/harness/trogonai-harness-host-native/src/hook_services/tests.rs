use super::*;

#[test]
fn a_component_is_named_after_its_file() {
    assert_eq!(
        handler_name("trogonai-herdr-hook").as_str(),
        "component.trogonai-herdr-hook"
    );
    assert_eq!(handler_name("we ird!").as_str(), "component.weird");
}

#[test]
fn a_file_that_is_not_there_is_an_error_and_one_that_is_not_a_component_is_inert() {
    assert!(matches!(
        HookComponent::from_file(Path::new("/nonexistent/trogonai-hook.wasm"), None),
        Err(HookLoadError::Read { .. })
    ));

    let directory = std::env::temp_dir().join(format!("trogonai-hook-inert-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("garbage.wasm");
    std::fs::write(&path, b"not a component").unwrap();
    let component = HookComponent::from_file(&path, None).expect("the file was read");
    let input = native::TurnStartInput {
        invocation: native::Invocation::new(native::Scope::interactive(directory.clone())),
    };
    let ran = futures_executor::block_on(native::TurnStartHandler::run(&component, input));
    assert_eq!(ran, Ok(()));
    component.shutdown();
    let _ = std::fs::remove_dir_all(directory);
}
