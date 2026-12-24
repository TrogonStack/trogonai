use super::*;

struct Fixed(BTreeMap<String, String>);

impl Environment for Fixed {
    fn var(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }

    fn snapshot(&self) -> Option<BTreeMap<String, String>> {
        Some(self.0.clone())
    }
}

fn fixed(pairs: &[(&str, &str)]) -> Fixed {
    Fixed(
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
    )
}

#[test]
fn only_allowlisted_host_variables_reach_a_child() {
    let environment = HostEnvironment::from_environment(&fixed(&[
        ("PATH", "/bin"),
        ("HOME", "/home/test"),
        ("OPENAI_API_KEY", "secret"),
        ("AWS_SECRET_ACCESS_KEY", "secret"),
    ]));
    let names: Vec<_> = environment.variables().keys().map(String::as_str).collect();
    assert_eq!(names, ["HOME", "PATH"]);
}

#[test]
fn a_child_always_has_a_path() {
    let environment = HostEnvironment::from_environment(&fixed(&[]));
    assert_eq!(
        environment.variables().get("PATH").map(String::as_str),
        Some(FALLBACK_PATH)
    );
}

#[test]
fn output_past_the_cap_is_counted_and_not_kept() {
    let mut tally = StreamTally::default();
    let first = tally.take(vec![b'a'; 3], 4).expect("kept");
    assert_eq!((first.bytes.len(), first.total_bytes, first.truncated), (3, 3, false));
    let second = tally.take(vec![b'b'; 3], 4).expect("partly kept");
    assert_eq!((second.bytes.len(), second.total_bytes, second.truncated), (1, 6, true));
    assert!(tally.take(vec![b'c'; 5], 4).is_none());
    let closing = tally.closing(false).expect("overflow is reported");
    assert_eq!(
        (closing.bytes.len(), closing.total_bytes, closing.truncated),
        (0, 11, true)
    );
}

#[test]
fn a_complete_stream_needs_no_closing_marker() {
    let mut tally = StreamTally::default();
    tally.take(vec![b'a'; 2], 4);
    assert!(tally.closing(false).is_none());
    assert!(tally.closing(true).is_some());
}

#[test]
fn a_working_directory_cannot_leave_the_root() {
    let root = std::env::temp_dir()
        .join(format!("trogonai-process-cwd-{}", std::process::id()))
        .canonicalize()
        .unwrap_or_else(|_| {
            let path = std::env::temp_dir().join(format!("trogonai-process-cwd-{}", std::process::id()));
            std::fs::create_dir_all(path.join("inside")).expect("fixture");
            path.canonicalize().expect("canonical")
        });
    assert_eq!(resolve_cwd(&root, None), Ok(root.clone()));
    assert_eq!(resolve_cwd(&root, Some("inside")), Ok(root.join("inside")));
    assert_eq!(resolve_cwd(&root, Some("..")), Err(values::ExecutionError::Denied));
    assert_eq!(resolve_cwd(&root, Some("/etc")), Err(values::ExecutionError::Denied));
    assert_eq!(
        resolve_cwd(&root, Some("missing")),
        Err(values::ExecutionError::NotFound)
    );
    std::fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn a_denied_service_refuses_before_anything_spawns() {
    let service = ProcessService::denied();
    let command = values::Command {
        program: "true".to_owned(),
        args: Vec::new(),
        cwd: None,
        env: Vec::new(),
        parent_environment: values::ParentEnvironment::Kept,
        timeout_millis: None,
        stdin: None,
    };
    assert_eq!(service.prepare(command).err(), Some(values::ExecutionError::Denied));
}

fn admitted(limits: ProcessLimits, approved: &[u8]) -> (ProcessService, PathBuf) {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "trogonai-process-input-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&root).expect("fixture");
    let admission = ProcessAdmission {
        environment: HostEnvironment::from_environment(&fixed(&[("PATH", "/usr/bin:/bin")])),
        limits,
    };
    let grant = ProcessGrant::new(&root, &admission).expect("grant");
    let service = ProcessService::admitted(grant)
        .with_authorizer(|_| true)
        .with_approved_input(approved.to_vec());
    (service, root)
}

fn cat() -> values::Command {
    values::Command {
        program: "sh".to_owned(),
        args: vec!["-c".to_owned(), "cat".to_owned()],
        cwd: None,
        env: Vec::new(),
        parent_environment: values::ParentEnvironment::Cleared,
        timeout_millis: None,
        stdin: None,
    }
}

async fn stdout_of(running: &Running) -> Vec<u8> {
    let mut receiver = running.events.lock().expect("events").take().expect("events once");
    let mut collected = Vec::new();
    while let Some(event) = receiver.recv().await {
        match event.expect("no error") {
            process::Event::Stdout(chunk) => collected.extend(chunk.bytes),
            process::Event::Exited(_) => break,
            process::Event::Stderr(_) => {}
        }
    }
    collected
}

#[tokio::test]
async fn only_the_approved_input_reaches_the_child_and_only_once() {
    let (service, root) = admitted(ProcessLimits::default(), b"approved\n");
    let resource = service
        .prepare(cat())
        .expect("prepared")
        .start()
        .await
        .expect("started");
    let running = service.running(resource.rep()).expect("registered");
    assert_eq!(running.write(b"other\n"), Err(values::ExecutionError::Denied));
    assert_eq!(running.write(b"approv"), Err(values::ExecutionError::Denied));
    assert_eq!(running.write(b"approved\n"), Ok(()));
    assert_eq!(running.write(b"approved\n"), Err(values::ExecutionError::Denied));
    running.launch().await.expect("launched");
    assert_eq!(running.write(b"approved\n"), Err(values::ExecutionError::Conflict));
    assert_eq!(stdout_of(&running).await, b"approved\n");
    std::fs::remove_dir_all(root).expect("cleanup");
}

#[tokio::test]
async fn unwritten_input_is_closed_empty_when_events_are_asked_for() {
    let limits = ProcessLimits {
        input_bytes: 11,
        ..ProcessLimits::default()
    };
    let (service, root) = admitted(limits, b"approved\n");
    let resource = service
        .prepare(cat())
        .expect("prepared")
        .start()
        .await
        .expect("started");
    let running = service.running(resource.rep()).expect("registered");
    running.launch_detached();
    assert!(stdout_of(&running).await.is_empty());
    std::fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn approved_input_past_the_cap_never_spawns() {
    let limits = ProcessLimits {
        input_bytes: 3,
        ..ProcessLimits::default()
    };
    let (service, root) = admitted(limits, b"approved\n");
    assert_eq!(service.prepare(cat()).err(), Some(values::ExecutionError::Failed));
    std::fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn a_service_with_no_approved_input_has_nothing_to_write() {
    let (service, root) = admitted(ProcessLimits::default(), b"");
    assert!(service.approved_input.is_none());
    std::fs::remove_dir_all(root).expect("cleanup");
}
