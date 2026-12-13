//! Unit tests for the `tool_component_selection` module.

use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::memory::FixedClock;

use super::*;
use trogonai_harness_types::ToolName;

use std::os::unix::fs::PermissionsExt;
use trogonai_harness_tool_roles::test_components::FILE_TOOLS;

fn builtin_registry() -> Registry {
    trogonai_harness_tools::builtin_registry("/nonexistent/managed-skills")
}

/// The directory `mise run harness:components` builds into, when it has been run.
fn built_components() -> Option<PathBuf> {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/components");
    TOOL_COMPONENTS
        .iter()
        .all(|name| directory.join(name).is_file())
        .then_some(directory)
}

/// Bytes no engine accepts, standing in for a built-in set that must not
/// be compiled when something else is selected.
const NOT_A_COMPONENT: &Embedded = &[EmbeddedComponent::new("trogonai-write-tool.wasm", b"not a component")];

/// The built components, read as a binary that embedded them would carry.
fn built_in_components(directory: &Path) -> &'static Embedded {
    let components: Vec<EmbeddedComponent<'static>> = TOOL_COMPONENTS
        .iter()
        .map(|name| {
            let bytes = std::fs::read(directory.join(name)).expect("a built component");
            EmbeddedComponent::new(name, Box::leak(bytes.into_boxed_slice()))
        })
        .collect();
    Box::leak(components.into_boxed_slice())
}

#[test]
fn a_binary_without_components_has_no_file_tools_and_says_why() {
    for environment in [MapEnvironment::new(), MapEnvironment::new().with(VARIABLE, "  ")] {
        let Err(error) = load_selected(&environment, None) else {
            panic!("a binary without components serves nothing");
        };
        assert!(error.contains("mise run harness:components"), "{error}");
    }
}

#[test]
fn native_is_refused_without_compiling_the_built_in_components() {
    for value in ["native", " Native "] {
        let Err(error) = load_selected(&MapEnvironment::new().with(VARIABLE, value), Some(NOT_A_COMPONENT)) else {
            panic!("`{value}` is refused");
        };
        assert!(error.contains("`native` is no longer a selection"), "{error}");
    }
}

#[test]
fn built_in_components_keep_their_compiled_code_in_the_profile() {
    assert_eq!(
        cache(&MapEnvironment::new().with("HOME", "/home/ada")),
        Some(PathBuf::from("/home/ada/.trogonai-agent"))
    );
    assert_eq!(
        cache(
            &MapEnvironment::new()
                .with("HOME", "/home/ada")
                .with("TROGONAI_AGENT_HOME", "/srv/agent")
        ),
        Some(PathBuf::from("/srv/agent"))
    );
    // With no profile there is nowhere to keep it, so it is compiled anew.
    assert_eq!(cache(&MapEnvironment::new()), None);
}

#[test]
fn a_refused_built_in_component_fails_the_launch() {
    let Err(error) = load_selected(&MapEnvironment::new(), Some(NOT_A_COMPONENT)) else {
        panic!("a refused built-in component is an error");
    };
    assert!(error.starts_with("the built-in tool components: "), "{error}");
    assert!(error.contains("trogonai-write-tool.wasm"), "{error}");
}

/// A scratch directory for one cache case, removed first so a rerun starts clean.
///
/// The path is resolved, because the cache refuses a profile reached through
/// a link and the temp directory can sit behind one (`/var` on macOS).
fn scratch(case: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("trogonai-tool-component-cache-{case}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("a scratch directory");
    root.canonicalize().expect("a resolved scratch directory")
}

#[test]
fn the_cache_is_not_kept_in_a_profile_that_does_not_exist() {
    let root = scratch("absent");
    assert_eq!(prepared_cache(&root.join("absent-parent/profile")), None);
    assert!(!root.join("absent-parent").exists());
    std::fs::remove_dir_all(root).expect("cleaned up");
}

#[cfg(unix)]
#[test]
fn the_cache_is_created_owner_only_inside_an_existing_profile() {
    let root = scratch("existing");
    let profile = root.join("profile");
    std::fs::create_dir(&profile).expect("a profile");
    // A level something else left open to others is closed, not trusted.
    std::fs::create_dir(profile.join("cache")).expect("an existing cache level");
    std::fs::set_permissions(profile.join("cache"), std::fs::Permissions::from_mode(0o755)).expect("opened to others");
    let directory = profile.join("cache/tool-components");
    assert_eq!(prepared_cache(&profile), Some(directory.clone()));
    for level in [profile.join("cache"), directory] {
        let mode = std::fs::metadata(&level).expect("created").permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{}", level.display());
    }
    std::fs::remove_dir_all(root).expect("cleaned up");
}

#[cfg(unix)]
#[test]
fn the_cache_is_not_kept_through_a_linked_profile() {
    let root = scratch("linked");
    let target = root.join("target");
    std::fs::create_dir(&target).expect("a target");
    let profile = root.join("profile");
    std::os::unix::fs::symlink(&target, &profile).expect("a link");
    assert_eq!(prepared_cache(&profile), None);
    assert!(!target.join("cache").exists());
    std::fs::remove_dir_all(root).expect("cleaned up");
}

#[test]
fn a_named_directory_is_served_instead_of_the_built_in_components() {
    let directory = std::env::temp_dir().join(format!("trogonai-tool-components-instead-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("a directory");
    let loaded = load_selected(
        &MapEnvironment::new().with(VARIABLE, directory.to_string_lossy().into_owned()),
        Some(NOT_A_COMPONENT),
    );
    let _ = std::fs::remove_dir_all(&directory);

    // The directory is what was read: its missing component is the error,
    // and the built-in set was never compiled.
    let Err(error) = loaded else {
        panic!("an empty directory is an error");
    };
    assert!(error.starts_with(VARIABLE), "{error}");
    assert!(error.contains("trogonai-workspace-read-tool.wasm"), "{error}");
}

#[test]
fn the_isolated_backend_serves_no_components_even_when_the_binary_carries_them() {
    let environment = MapEnvironment::new().with(crate::execution_backend::BACKEND_VARIABLE, "docker");
    assert!(
        load_selected(&environment, Some(NOT_A_COMPONENT))
            .expect("nothing is compiled")
            .is_none()
    );
}

#[test]
fn built_in_components_serve_every_file_tool_when_nothing_is_selected() {
    let Some(directory) = built_components() else {
        eprintln!("skipping: needs the tool components; run mise run harness:components");
        return;
    };
    let compiled = load_selected(&MapEnvironment::new(), Some(built_in_components(&directory)))
        .expect("the built-in components load")
        .expect("the built-in components are selected");
    let names: Vec<&str> = compiled.names().map(ToolName::as_str).collect();
    assert_eq!(names, FILE_TOOLS);
}

/// A release embeds exactly the components a directory must hold.
#[cfg(trogonai_embedded_tool_components)]
#[test]
fn the_embedded_components_are_the_listed_components() {
    let embedded: Vec<&str> = EMBEDDED
        .expect("embedded")
        .iter()
        .map(EmbeddedComponent::name)
        .collect();
    assert_eq!(embedded, TOOL_COMPONENTS);
}

/// A release's precompiled code runs on this binary's own engine, so a
/// launch loads it as it is: with nothing left to compile from, each
/// component still loads.
#[cfg(trogonai_embedded_precompiled_tool_components)]
#[allow(unsafe_code, reason = "the code is the release's own, as `embedded!` vouches")]
#[test]
fn a_release_loads_its_precompiled_components_without_compiling() {
    let precompiled_only: Vec<EmbeddedComponent<'static>> = EMBEDDED
        .expect("embedded")
        .iter()
        .map(|component| {
            let code = component.precompiled().expect("precompiled code");
            // SAFETY: the release's own code, as `embedded!` vouches.
            unsafe { EmbeddedComponent::new(component.name(), b"not a component").with_precompiled(code) }
        })
        .collect();
    let compiled = compile_embedded_tool_components(&precompiled_only, None).expect("the precompiled code loads");
    let names: Vec<&str> = compiled.names().map(ToolName::as_str).collect();
    assert_eq!(names, FILE_TOOLS);
}

#[test]
fn a_directory_without_the_components_fails_the_launch_and_names_what_is_missing() {
    let directory = std::env::temp_dir().join(format!("trogonai-tool-components-empty-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("a directory");
    let loaded = load_selected(
        &MapEnvironment::new().with(VARIABLE, directory.to_string_lossy().into_owned()),
        None,
    );
    let _ = std::fs::remove_dir_all(&directory);

    let Err(error) = loaded else {
        panic!("a missing component is an error");
    };
    assert!(error.starts_with(VARIABLE), "{error}");
    assert!(error.contains("trogonai-workspace-read-tool.wasm"), "{error}");
}

#[test]
fn the_isolated_backend_registers_nothing_and_leaves_the_registry_to_it() {
    let mut registry = builtin_registry();
    let before: Vec<ToolName> = registry.names().cloned().collect();

    register_with(
        None,
        &mut registry,
        Path::new("/work"),
        Arc::new(FixedClock::new()),
        Arc::new(Tracer::disabled()),
    )
    .expect("nothing to do");

    assert_eq!(registry.names().cloned().collect::<Vec<_>>(), before);
}

#[test]
fn selected_components_serve_the_file_tools_under_their_names() {
    let Some(directory) = built_components() else {
        eprintln!("skipping: needs the tool components; run mise run harness:components");
        return;
    };
    let compiled =
        compile(&Source::Directory(paths(&directory).expect("the components are there"))).expect("the components load");
    let workspace = std::env::temp_dir().canonicalize().expect("a canonical temp directory");
    let mut registry = builtin_registry();
    let before: Vec<ToolName> = registry.names().cloned().collect();

    register_with(
        Some(&compiled),
        &mut registry,
        &workspace,
        Arc::new(FixedClock::new()),
        Arc::new(Tracer::disabled()),
    )
    .expect("the components register");

    // Exactly the file tools are added; the registry orders by name, so
    // the advertised order is the one the native tools had.
    let mut expected = before;
    expected.extend(FILE_TOOLS.map(|name| ToolName::new(name).expect("name")));
    expected.sort();
    assert_eq!(registry.names().cloned().collect::<Vec<_>>(), expected);
    for name in ["read_file", "grep_files", "glob_files"] {
        let tool = registry.get(&ToolName::new(name).expect("name")).expect("registered");
        assert!(
            tool.host_execution_policy().is_some(),
            "{name} is served by its component"
        );
        assert!(!tool.requires_approval(), "{name} reads only");
    }
    for name in ["write_file", "edit_file"] {
        let tool = registry.get(&ToolName::new(name).expect("name")).expect("registered");
        assert!(
            tool.host_execution_policy().is_some(),
            "{name} is served by its component"
        );
        assert!(tool.requires_approval(), "{name} changes files");
        assert!(
            tool.file_mutation().is_some(),
            "{name} is admitted as a staged file change"
        );
    }
    // A folder is approved as a path, not staged as content, and declares
    // the directory it makes so auto mode can tell what it creates.
    let folder = registry
        .get(&ToolName::new("create_folder").expect("name"))
        .expect("create_folder");
    assert!(
        folder.host_execution_policy().is_some(),
        "create_folder is served by its component"
    );
    assert!(folder.requires_approval());
    assert!(folder.file_mutation().is_none());
    assert_eq!(
        folder.created_directory(&serde_json::json!({"path": "out/new"})),
        Some("out/new".to_owned())
    );
    // A removal is approved as the path it names, is not staged, and makes
    // no directory, so auto mode never waves it past the reviewer.
    let delete = registry
        .get(&ToolName::new("delete_file").expect("name"))
        .expect("delete_file");
    assert!(
        delete.host_execution_policy().is_some(),
        "delete_file is served by its component"
    );
    assert!(delete.requires_approval());
    assert!(delete.file_mutation().is_none());
    assert_eq!(delete.created_directory(&serde_json::json!({"path": "old.txt"})), None);
    // A move or a copy names two paths, so it is approved as a whole and
    // run directly; neither is staged nor passes for a new directory.
    for name in ["rename_file", "copy_file"] {
        let tool = registry.get(&ToolName::new(name).expect("name")).expect("registered");
        assert!(
            tool.host_execution_policy().is_some(),
            "{name} is served by its component"
        );
        assert!(tool.requires_approval(), "{name} changes files");
        assert!(tool.file_mutation().is_none(), "{name} is not staged");
        assert_eq!(tool.created_directory(&serde_json::json!({})), None);
    }
    // A tool no selected component serves is still the native one.
    let info = registry
        .get(&ToolName::new("file_info").expect("name"))
        .expect("file_info");
    assert!(info.host_execution_policy().is_none());
}
