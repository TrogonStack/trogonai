use super::*;

fn argv(s: &str) -> Vec<String> {
    s.split_whitespace().map(String::from).collect()
}

fn sized(s: &str, cwd: &Path) -> Size {
    size_with(&argv(s), cwd, &CargoEnv::default())
}

#[test]
fn builds_and_tests_are_told_apart_from_other_commands() {
    for build in [
        "cargo build",
        "/usr/bin/cargo +nightly -C sub nextest run",
        "cargo --config x=1 clippy --all-targets",
        "cargo fix --allow-dirty",
        "bazel --batch test //...",
        "bazel --output_user_root /cache build //...",
        "make -C dir",
        "make test -- -n",
        "ninja -C out",
    ] {
        assert!(is_build(&argv(build)), "{build}");
    }
    for light in [
        "cargo fmt",
        "cargo metadata",
        "cargo",
        "bazel query //...",
        "bazel --output_base /ob info",
        "git status",
        "sh -c make",
        "make --version",
        "make -n all",
        "ninja -t targets",
        "ninja -tclean",
    ] {
        assert!(!is_build(&argv(light)), "{light}");
    }
}

#[test]
fn a_build_over_an_existing_target_is_a_rebuild() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(".git")).unwrap();
    let member = root.path().join("crates/a");
    std::fs::create_dir_all(&member).unwrap();
    let cold = sized("cargo build", &member);
    assert_eq!((cold.kind, cold.cpu, cold.mem_mb), (Kind::Cold, 8, 3000));

    std::fs::create_dir(root.path().join("target")).unwrap();
    std::fs::write(root.path().join("target/CACHEDIR.TAG"), "").unwrap();
    let warm = sized("cargo test -p a", &member);
    assert_eq!((warm.kind, warm.cpu, warm.mem_mb), (Kind::Rebuild, 2, 1000));

    assert_eq!(sized("cargo build --target-dir fresh", &member).kind, Kind::Cold);
    assert_eq!(
        sized("cargo test -- --target-dir fresh", &member).kind,
        Kind::Rebuild,
        "arguments after -- are the test binary's"
    );
}

#[test]
fn the_target_dir_is_found_where_cargo_looks() {
    let root = tempfile::tempdir().unwrap();
    let shared = root.path().join("shared-target");
    std::fs::create_dir(&shared).unwrap();
    std::fs::write(shared.join("CACHEDIR.TAG"), "").unwrap();
    let project = root.path().join("project");
    std::fs::create_dir_all(project.join(".cargo")).unwrap();
    std::fs::create_dir(project.join(".git")).unwrap();
    std::fs::write(
        project.join(".cargo/config.toml"),
        "[build]\ntarget-dir = \"../shared-target\"\n",
    )
    .unwrap();
    assert_eq!(sized("cargo check", &project).kind, Kind::Rebuild, "config.toml");

    let elsewhere = root.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    assert_eq!(sized("cargo check", &elsewhere).kind, Kind::Cold);
    assert_eq!(sized("cargo -C ../project check", &elsewhere).kind, Kind::Rebuild, "-C");
    assert_eq!(
        sized("cargo check --manifest-path ../project/Cargo.toml", &elsewhere).kind,
        Kind::Rebuild,
        "--manifest-path"
    );
    std::fs::create_dir(project.join("own-target")).unwrap();
    std::fs::write(project.join("own-target/CACHEDIR.TAG"), "").unwrap();
    assert_eq!(
        sized("cargo -C ../project check --target-dir own-target", &elsewhere).kind,
        Kind::Rebuild,
        "--target-dir after -C"
    );
    assert_eq!(
        sized("cargo -C ../project check --manifest-path Cargo.toml", &elsewhere).kind,
        Kind::Rebuild,
        "--manifest-path after -C"
    );
    let env = CargoEnv {
        target_dir: Some(shared),
        home: None,
    };
    assert_eq!(
        size_with(&argv("cargo check"), &elsewhere, &env).kind,
        Kind::Rebuild,
        "environment"
    );
    let home = CargoEnv {
        target_dir: None,
        home: Some(project.join(".cargo")),
    };
    assert_eq!(
        size_with(&argv("cargo check"), &elsewhere, &home).kind,
        Kind::Rebuild,
        "Cargo home"
    );
}

#[test]
fn asked_jobs_set_the_cpu() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(sized("cargo build -j 3", dir.path()).cpu, 3);
    assert_eq!(sized("make -j12", dir.path()).cpu, 12);
    assert_eq!(
        sized("cargo build --jobs=40", dir.path()).cpu,
        40,
        "the daemon cuts it to a lane"
    );
    assert_eq!(
        sized("cargo run -- -j 12", dir.path()).cpu,
        8,
        "-j after -- is the program's"
    );
    assert_eq!(sized("git log -j 9", dir.path()).cpu, 1, "light work stays light");
}

#[test]
fn a_named_target_dir_is_reported_and_the_default_is_not() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir_all(project.join(".cargo")).unwrap();
    std::fs::create_dir(project.join(".git")).unwrap();
    assert_eq!(sized("cargo build", &project).target_dir, None, "default target/");
    assert_eq!(sized("make", &project).target_dir, None, "not Cargo");
    assert_eq!(
        sized("cargo -C sub build --target-dir t", &project).target_dir,
        Some(project.join("sub").join("t"))
    );
    std::fs::write(
        project.join(".cargo/config.toml"),
        "[build]\ntarget-dir = \"../shared-target\"\n",
    )
    .unwrap();
    assert_eq!(
        sized("cargo build", &project).target_dir,
        Some(project.join("../shared-target"))
    );
}
