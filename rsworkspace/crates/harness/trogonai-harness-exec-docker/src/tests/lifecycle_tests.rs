use super::*;
use std::os::unix::fs::PermissionsExt;
use std::time::Instant;

fn shared_launcher() -> &'static std::path::Path {
    static LAUNCHER: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    LAUNCHER.get_or_init(|| {
        let directory = std::env::temp_dir().join(format!("trogonai-docker-launcher-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("launcher directory");
        let launcher = directory.join("launcher");
        std::fs::write(
            &launcher,
            "#!/bin/sh\nexec /bin/sh \"${0%/*}/docker-lifecycle-body\" \"$@\"\n",
        )
        .expect("launcher");
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700)).expect("mode");
        launcher
    })
}

fn install_wrapper(backend: &mut DockerBackend, workspace: &Workspace, body: &str) {
    std::fs::write(
        workspace.0.join("docker-lifecycle-body"),
        // Every fixture is a daemon sharing the host's user IDs; the backend
        // asks that before its first create.
        format!(
            "root=${{0%/*}}\nprintf '%s\\n' \"$1\" >> \"$root/operations\"\nif test \"$1\" = info; then printf '[\"name=seccomp,profile=builtin\"]'; exit 0; fi\n{body}\n"
        ),
    )
    .expect("body");
    let wrapper = workspace.0.join("docker-lifecycle-fixture");
    let _ = std::fs::remove_file(&wrapper);
    std::os::unix::fs::symlink(shared_launcher(), &wrapper).expect("wrapper");
    backend.docker = Some(wrapper);
}

fn await_marker(workspace: &Workspace, worker: &std::thread::JoinHandle<Result<(), ProcessError>>) -> bool {
    let started = Instant::now();
    while !workspace.0.join("entered").exists() {
        if worker.is_finished() || started.elapsed() >= Duration::from_secs(5) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

#[test]
fn independent_backends_reusing_an_owner_receive_distinct_attempt_names() {
    let workspace = Workspace::new();
    let shared_owner = owner();
    for _ in 0..2 {
        let mut backend = DockerBackend::new(&workspace.0, image(), shared_owner.clone()).expect("backend");
        install_wrapper(
            &mut backend,
            &workspace,
            r#"
if test "$1" = create; then printf '%s\n' "$4" >> "$root/names"; exit 1; fi
exit 0
"#,
        );
        assert!(
            backend
                .start_request(Pipeline::of(vec![Command::new("/bin/sh")]))
                .is_err()
        );
    }
    let names = std::fs::read_to_string(workspace.0.join("names")).expect("names");
    let names: Vec<_> = names.lines().collect();
    assert_eq!(names.len(), 2);
    assert_ne!(names[0], names[1]);
}

#[test]
fn cancellation_during_create_never_submits_start_and_reclaims_the_created_container() {
    for force in [false, true] {
        let workspace = Workspace::new();
        let mut backend = backend(&workspace);
        install_wrapper(
            &mut backend,
            &workspace,
            r#"
if test "$1" = create; then
  : > "$root/entered"
  while test ! -e "$root/release"; do sleep 0.01; done
fi
exit 0
"#,
        );
        let pipeline = Pipeline::of(vec![Command::new("/bin/sh")]);
        let cancel = if force {
            pipeline.force.clone()
        } else {
            pipeline.cancel.clone()
        };
        let worker = std::thread::spawn(move || backend.start_request(pipeline).map(drop));
        let entered = await_marker(&workspace, &worker);
        cancel.cancel();
        std::fs::write(workspace.0.join("release"), b"").expect("release create");
        let result = worker.join().expect("worker");
        assert!(entered, "setup did not enter fixture: {result:?}");
        assert!(matches!(result, Err(ProcessError::Cancelled)), "{result:?}");
        let operations = std::fs::read_to_string(workspace.0.join("operations")).expect("operations");
        assert!(
            !operations.lines().any(|operation| operation == "start"),
            "{operations}"
        );
        assert!(operations.lines().any(|operation| operation == "rm"), "{operations}");
    }
}

#[test]
fn cancellation_interrupts_relay_installation_and_readiness() {
    for phase in ["install", "ready"] {
        let workspace = Workspace::new();
        let mut backend = backend(&workspace).with_egress(Arc::new(TestBroker {
            address: "127.0.0.1:9".parse().expect("loopback"),
        }));
        let body = format!(
            r#"
case "$1" in
start) exec sleep 60 ;;
exec)
  if test "$5" = --install-ca; then
    cat >/dev/null
    if test "{phase}" = install; then
      : > "$root/entered"
      while test ! -e "$root/release"; do sleep 0.01; done
    fi
    exit 0
  fi
  : > "$root/entered"
  exec sleep 60 ;;
esac
exit 0
"#
        );
        install_wrapper(&mut backend, &workspace, &body);
        let pipeline = Pipeline::of(vec![Command::new("/bin/sh")]);
        let cancel = pipeline.cancel.clone();
        let worker = std::thread::spawn(move || backend.start_request(pipeline).map(drop));
        let entered = await_marker(&workspace, &worker);
        let cancelled_at = Instant::now();
        cancel.cancel();
        std::fs::write(workspace.0.join("release"), b"").expect("release setup");
        let result = worker.join().expect("worker");
        assert!(entered, "{phase}: setup did not enter fixture: {result:?}");
        assert!(matches!(result, Err(ProcessError::Cancelled)), "{phase}: {result:?}");
        assert!(
            cancelled_at.elapsed() < Duration::from_secs(2),
            "{phase}: cancellation waited for readiness timeout"
        );
        let operations = std::fs::read_to_string(workspace.0.join("operations")).expect("operations");
        assert!(operations.lines().any(|operation| operation == "rm"), "{operations}");
    }
}

#[test]
#[ignore = "requires Docker and TROGONAI_AGENT_DOCKER_TEST_IMAGE"]
fn an_ambiguous_create_reply_reclaims_the_real_container_before_returning() {
    for failure in ["nonzero", "timeout"] {
        let workspace = Workspace::new();
        let mut backend = live(&workspace);
        let verifier = backend.clone();
        let body = format!(
            r#"
if test "$1" = create; then
  docker "$@" >/dev/null || exit 1
  if test "{failure}" = timeout; then exec sleep 30; fi
  exit 1
fi
exec docker "$@"
"#
        );
        install_wrapper(&mut backend, &workspace, &body);
        let result = run(
            &backend,
            "printf delivered > /workspace/delivered",
            Duration::from_secs(20),
            1024,
        );
        assert!(result.is_err());
        let listing = control::control(
            verifier.executable().expect("Docker"),
            &[
                "ps".into(),
                "--all".into(),
                "--quiet".into(),
                "--filter".into(),
                format!("label={OWNER_LABEL}={}", verifier.owner.as_str()),
            ],
        )
        .expect("list containers");
        verifier.cleanup_orphans().expect("fixture recovery");
        assert!(listing.status.success());
        assert!(
            listing.stdout.is_empty(),
            "{failure}: a created container survived the failed reply"
        );
        assert!(!workspace.0.join("delivered").exists());
    }
}

#[test]
#[ignore = "requires Docker and TROGONAI_AGENT_DOCKER_TEST_IMAGE"]
fn failed_create_never_removes_a_container_owned_by_another_attempt() {
    for foreign_owner in [false, true] {
        let workspace = Workspace::new();
        let mut backend = live(&workspace);
        let verifier = backend.clone();
        let previous_owner = if foreign_owner { owner() } else { backend.owner.clone() };
        let previous_attempt = if foreign_owner { "$4" } else { "previous" };
        let body = format!(
            r#"
if test "$1" = create; then
  docker create --name "$4" --label "{OWNER_LABEL}={previous_owner}" --label "org.trogonstack.trogonai.execution-attempt={previous_attempt}" --entrypoint /bin/sh {image} -c 'exit 0' >/dev/null || exit 2
  printf '%s' "$4" > "$root/collision-name"
  exit 1
fi
exec docker "$@"
"#,
            previous_owner = previous_owner.as_str(),
            image = backend.image
        );
        install_wrapper(&mut backend, &workspace, &body);
        assert!(run(&backend, "exit 0", Duration::from_secs(10), 100).is_err());
        let name = std::fs::read_to_string(workspace.0.join("collision-name")).expect("name");
        let present = control::control(
            verifier.executable().expect("Docker"),
            &["inspect".into(), name.clone()],
        )
        .expect("inspect")
        .status
        .success();
        control::remove(verifier.executable().expect("Docker"), &name).expect("fixture cleanup");
        assert!(present, "a failed create removed an existing container");
    }
}
