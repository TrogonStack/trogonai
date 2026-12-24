//! Durable review evidence from actual isolated capture, with no revived authority.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]
#[path = "support/child_output_durable.rs"]
mod support;

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::num::NonZeroUsize;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as OsCommand, Stdio};
use std::time::{Duration, Instant};
use trogon_std::env::{ReadEnv as _, SystemEnv};

use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_host::{CancelToken, Command};
use trogonai_harness_host_native::child_output::CaptureRequest;
use trogonai_harness_host_native::child_output::durable::{
    ChildOutputId, HostValidationPolicyId, OutputReceipt, OutputRegistryError, OutputRegistryLimits,
};
use trogonai_harness_types::ContentHash;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use support::{Fixture, host, registry, registry_limits};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host_native::child_output::durable::ChildOutputRegistry;
use trogonai_harness_host_native::{BlockingTimer, SystemClock, open_private_dir};
fn id() -> ChildOutputId {
    ChildOutputId::new("actual-output").unwrap()
}
fn policy() -> HostValidationPolicyId {
    HostValidationPolicyId::new("synthetic-validation-v1").unwrap()
}
fn ack(fixture: &Fixture, output: &trogonai_harness_host_native::child_output::ChildOutput) -> OutputReceipt {
    block_on(registry(&fixture.root.join("evidence"), registry_limits()).retain(id(), output, policy()))
        .expect("actual captured patch and validation must be durably ACKed before closing")
}
fn record_file(root: &Path) -> PathBuf {
    let entries = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    assert!(entries.len() <= 16, "bounded owned storage namespace");
    let records = entries
        .into_iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 1, "one complete bounded registry record");
    records[0].clone()
}
#[test]
fn actual_patch_postimages_and_validation_reopen_after_close_drop_and_new_handles() {
    let fixture = Fixture::new();
    fixture.edit(b"retained text\n");
    fs::write(fixture.child.join("binary.dat"), b"\0retained\xfe").unwrap();
    fs::remove_file(fixture.child.join("remove.txt")).unwrap();
    let native = host();
    let output = fixture.capture(&native);
    let before = fixture.parent_state();
    let expected_patch = output.patch().to_vec();
    let expected_source = output.source_revision().clone();
    let receipt = ack(&fixture, &output);
    block_on(native.close(&output)).unwrap();
    drop(output);
    drop(native);
    let fresh = registry(&fixture.root.join("evidence"), registry_limits());
    let page = block_on(fresh.list(NonZeroUsize::new(1).unwrap(), None)).unwrap();
    assert_eq!(page.outputs, vec![receipt.clone()]);
    assert!(page.next.is_none());
    let retained = block_on(fresh.reopen(&id())).unwrap();
    assert_eq!(retained.receipt(), &receipt);
    assert_eq!(retained.patch(), expected_patch);
    assert_eq!(retained.base().as_str(), fixture.base);
    assert_eq!(retained.source_revision(), &expected_source);
    assert_eq!(retained.workspace(), fixture.child);
    assert_eq!(retained.parent(), fixture.parent);
    assert_eq!(retained.validation().policy, policy());
    assert!(retained.validation().status.is_success());
    assert_eq!(retained.validation().stdout, b"validated");
    assert!(retained.validation().stderr.is_empty());
    assert_eq!(retained.validation().patch_digest, receipt.patch_digest);
    assert_eq!(receipt.patch_digest, ContentHash::of(&expected_patch));
    assert_eq!(
        retained.postimages()[Path::new("shared.txt")].as_ref().unwrap().digest,
        ContentHash::of(b"retained text\n")
    );
    assert_eq!(
        retained.postimages()[Path::new("binary.dat")].as_ref().unwrap().digest,
        ContentHash::of(b"\0retained\xfe")
    );
    assert_eq!(retained.postimages()[Path::new("remove.txt")], None);
    assert!(matches!(
        block_on(fresh.apply(&host(), &fixture.parent, &retained, None)),
        Err(OutputRegistryError::AuthorityRequired)
    ));
    assert_eq!(fixture.parent_state(), before);
    assert_eq!(fs::read(fixture.child.join("shared.txt")).unwrap(), b"retained text\n");
}
#[test]
fn stable_output_identity_retries_exactly_and_conflicting_evidence_refuses() {
    let fixture = Fixture::new();
    fixture.edit(b"first\n");
    let output = fixture.capture(&host());
    let before = fixture.parent_state();
    let fresh = registry(&fixture.root.join("evidence"), registry_limits());
    let receipt = ack(&fixture, &output);
    assert_eq!(block_on(fresh.retain(id(), &output, policy())).unwrap(), receipt);
    fixture.edit(b"changed\n");
    let changed = fixture.capture(&host());
    assert_eq!(
        block_on(fresh.retain(id(), &changed, policy())),
        Err(OutputRegistryError::Conflict)
    );
    assert_eq!(
        block_on(fresh.retain(id(), &output, HostValidationPolicyId::new("different-policy").unwrap())),
        Err(OutputRegistryError::Conflict)
    );
    let second = ChildOutputId::new("distinct-output").unwrap();
    let other = block_on(fresh.retain(second.clone(), &output, policy())).unwrap();
    assert_eq!(other.patch_digest, receipt.patch_digest);
    assert_ne!(other.id, receipt.id);
    let first = block_on(fresh.list(NonZeroUsize::new(1).unwrap(), None)).unwrap();
    assert_eq!(first.outputs.len(), 1);
    let second_page = block_on(fresh.list(
        NonZeroUsize::new(1).unwrap(),
        Some(first.next.as_ref().expect("bounded continuation")),
    ))
    .unwrap();
    assert_eq!(second_page.outputs.len(), 1);
    assert_ne!(first.outputs[0].id, second_page.outputs[0].id);
    assert!(second_page.next.is_none());
    assert_eq!(fixture.parent_state(), before);
}
#[test]
fn durable_validation_evidence_excludes_command_arguments_and_environment_values() {
    let fixture = Fixture::new();
    fixture.edit(b"safe evidence\n");
    let mut request = fixture.request();
    request.validation = Command::new("/bin/sh")
        .arg("-c")
        .arg("test \"$TROGONAI_DURABLE_PROBE\" = env-probe; printf validated")
        .arg("argv-probe")
        .with_only(BTreeMap::from([("TROGONAI_DURABLE_PROBE".into(), "env-probe".into())]));
    let output = block_on(host().capture(request, CancelToken::new())).unwrap();
    let receipt = ack(&fixture, &output);
    let bytes = fs::read(record_file(&fixture.root.join("evidence"))).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains("argv-probe"));
    assert!(!text.contains("env-probe"));
    assert!(!text.contains("TROGONAI_DURABLE_PROBE"));
    let retained = block_on(registry(&fixture.root.join("evidence"), registry_limits()).reopen(&id())).unwrap();
    assert_eq!(retained.receipt(), &receipt);
    assert_eq!(retained.validation().program, Path::new("/bin/sh"));
    assert_eq!(retained.validation().cwd, fixture.child);
    assert_eq!(retained.validation().stdout, b"validated");
    assert!(retained.validation().status.is_success());
}
#[test]
fn record_count_and_total_byte_bounds_refuse_without_truncated_success() {
    let fixture = Fixture::new();
    fixture.edit(b"a real patch larger than one byte\n");
    let output = fixture.capture(&host());
    let before = fixture.parent_state();
    let tiny = registry(
        &fixture.root.join("evidence"),
        OutputRegistryLimits::new(1, 1, 1, Duration::from_secs(1)).unwrap(),
    );
    assert_eq!(
        block_on(tiny.retain(id(), &output, policy())),
        Err(OutputRegistryError::Bounds)
    );
    assert!(
        fs::read_dir(fixture.root.join("evidence")).unwrap().all(|entry| entry
            .unwrap()
            .path()
            .extension()
            .is_none_or(|ext| ext != "json"))
    );
    let limited = registry(
        &fixture.root.join("evidence"),
        OutputRegistryLimits::new(512 * 1024, 1, 512 * 1024, Duration::from_secs(1)).unwrap(),
    );
    let receipt = block_on(limited.retain(id(), &output, policy())).unwrap();
    assert_eq!(
        block_on(limited.retain(ChildOutputId::new("overflow").unwrap(), &output, policy())),
        Err(OutputRegistryError::Bounds)
    );
    assert_eq!(block_on(limited.reopen(&id())).unwrap().receipt(), &receipt);
    assert_eq!(fixture.parent_state(), before);
}
#[test]
fn corrupt_record_version_or_content_refuses_instead_of_hiding_evidence() {
    let fixture = Fixture::new();
    fixture.edit(b"review me\n");
    let output = fixture.capture(&host());
    ack(&fixture, &output);
    let before = fixture.parent_state();
    let path = record_file(&fixture.root.join("evidence"));
    let original = fs::read(&path).unwrap();
    for bytes in [
        b"{\"version\":999}".to_vec(),
        original[..original.len() / 2].to_vec(),
        b"{\"version\":1,\"forged\":true}".to_vec(),
    ] {
        fs::write(&path, bytes).unwrap();
        let fresh = registry(&fixture.root.join("evidence"), registry_limits());
        assert!(matches!(
            block_on(fresh.reopen(&id())),
            Err(OutputRegistryError::InvalidEvidence)
        ));
        assert!(matches!(
            block_on(fresh.list(NonZeroUsize::new(1).unwrap(), None)),
            Err(OutputRegistryError::InvalidEvidence)
        ));
        assert_eq!(fixture.parent_state(), before);
    }
    fs::write(path, original).unwrap();
}
#[test]
fn linked_or_nonprivate_records_cannot_reactivate_retained_output() {
    let fixture = Fixture::new();
    fixture.edit(b"review me\n");
    let output = fixture.capture(&host());
    ack(&fixture, &output);
    let before = fixture.parent_state();
    let path = record_file(&fixture.root.join("evidence"));
    let real = fixture.root.join("outside.json");
    fs::rename(&path, &real).unwrap();
    symlink(&real, &path).unwrap();
    assert!(matches!(
        block_on(registry(&fixture.root.join("evidence"), registry_limits()).reopen(&id())),
        Err(OutputRegistryError::UnsafePath)
    ));
    fs::remove_file(&path).unwrap();
    fs::hard_link(&real, &path).unwrap();
    assert!(matches!(
        block_on(registry(&fixture.root.join("evidence"), registry_limits()).reopen(&id())),
        Err(OutputRegistryError::UnsafePath)
    ));
    fs::remove_file(&path).unwrap();
    fs::rename(real, &path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        block_on(registry(&fixture.root.join("evidence"), registry_limits()).reopen(&id())),
        Err(OutputRegistryError::UnsafePath)
    ));
    assert_eq!(fixture.parent_state(), before);
}
#[test]
fn unknown_ids_are_typed_refusals_and_invalid_names_never_become_paths() {
    let fixture = Fixture::new();
    let fresh = registry(&fixture.root.join("evidence"), registry_limits());
    assert!(matches!(
        block_on(fresh.reopen(&id())),
        Err(OutputRegistryError::Unknown)
    ));
    for name in ["", "../outside", "a/b", "a\\b", "bad\0id"] {
        assert!(ChildOutputId::new(name).is_err());
        assert!(HostValidationPolicyId::new(name).is_err());
    }
    assert!(OutputRegistryLimits::new(0, 1, 1, Duration::from_secs(1)).is_err());
    assert!(OutputRegistryLimits::new(1, 0, 1, Duration::from_secs(1)).is_err());
    assert!(OutputRegistryLimits::new(1, 1, 1, Duration::ZERO).is_err());
}

struct OwnedProcess {
    child: Child,
    report: PathBuf,
    reaped: bool,
}
impl OwnedProcess {
    fn spawn(fixture: &Fixture, action: &str, hold: bool) -> Self {
        Self::spawn_gated(fixture, action, hold, None)
    }
    fn spawn_gated(fixture: &Fixture, action: &str, hold: bool, gate: Option<&str>) -> Self {
        let report = fixture.root.join(format!("process-{action}.json"));
        let log = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(fixture.root.join(format!("process-{action}.log")))
            .unwrap();
        let mut command = OsCommand::new(std::env::current_exe().unwrap());
        command
            .args(["--ignored", "--exact", "durable_output_process", "--nocapture"])
            .env_clear()
            .env("TROGONAI_AGENT_CHILD_OUTPUT_ROOT", &fixture.root)
            .env("TROGONAI_AGENT_CHILD_OUTPUT_ACTION", action)
            .env("TROGONAI_AGENT_CHILD_OUTPUT_HOLD", if hold { "1" } else { "0" });
        if let Some(gate) = gate {
            command.env("TROGONAI_AGENT_CHILD_OUTPUT_REPORT_GATE", gate);
        }
        let child = command
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .spawn()
            .unwrap();
        Self {
            child,
            report,
            reaped: false,
        }
    }
    fn report(&self) -> Value {
        let end = Instant::now() + Duration::from_secs(10);
        while !self.report.exists() {
            assert!(Instant::now() < end, "owned durable output process report deadline");
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut bytes = Vec::new();
        File::open(&self.report)
            .unwrap()
            .take(64 * 1024 + 1)
            .read_to_end(&mut bytes)
            .unwrap();
        assert!(bytes.len() <= 64 * 1024);
        serde_json::from_slice(&bytes).unwrap()
    }
    fn kill_and_reap(&mut self) {
        assert!(self.child.try_wait().unwrap().is_none());
        self.child.kill().unwrap();
        assert_eq!(self.child.wait().unwrap().signal(), Some(9));
        self.reaped = true;
    }
    fn finish(&mut self) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                self.reaped = true;
                assert!(status.success());
                return;
            }
            assert!(Instant::now() < end, "owned process exit deadline");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
impl Drop for OwnedProcess {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
fn report_gate(root: &Path) {
    let Ok(gate) = SystemEnv.var("TROGONAI_AGENT_CHILD_OUTPUT_REPORT_GATE") else {
        return;
    };
    assert!(
        !gate.is_empty() && gate.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-'),
        "report gate must be a single fixture leaf"
    );
    let dir = root.join(format!("report-gate-{gate}"));
    fs::create_dir(&dir).unwrap();
    let mut created = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(dir.join("created"))
        .unwrap();
    writeln!(created, "{}", std::process::id()).unwrap();
    created.sync_all().unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while !dir.join("resume").exists() {
        assert!(Instant::now() < end, "owned report publication gate deadline");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn report(root: &Path, action: &str, value: &Value) {
    let final_path = root.join(format!("process-{action}.json"));
    let stage_path = root.join(format!("process-{action}.json.incomplete"));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&stage_path)
        .unwrap();
    report_gate(root);
    file.write_all(&serde_json::to_vec(value).unwrap()).unwrap();
    file.sync_all().unwrap();
    drop(file);
    // link fails if the final name exists, so publication keeps create-new behavior.
    fs::hard_link(&stage_path, &final_path).unwrap();
    fs::remove_file(&stage_path).unwrap();
    File::open(root).unwrap().sync_all().unwrap();
}
#[test]
#[ignore = "owned process helper for actual capture and fresh durable reopen"]
fn durable_output_process() {
    let root = PathBuf::from(SystemEnv.var_os("TROGONAI_AGENT_CHILD_OUTPUT_ROOT").unwrap());
    let action = SystemEnv.var("TROGONAI_AGENT_CHILD_OUTPUT_ACTION").unwrap();
    let fresh = registry(&root.join("evidence"), registry_limits());
    let result = if action == "capture" {
        let native = host();
        let request = CaptureRequest {
            parent: root.join("parent"),
            child: root.join("child"),
            base: trogonai_harness_host_native::child_output::GitRevision::expected(support::revision(
                &root.join("parent"),
            )),
            validation: support::validation("printf validated"),
        };
        let output = block_on(native.capture(request, CancelToken::new())).unwrap();
        block_on(fresh.retain(id(),&output,policy())).map(|receipt|json!({"kind":"ack","id":receipt.id.as_str(),"digest":format!("{:?}",receipt.patch_digest),"validation_stdout":"validated","pid":std::process::id()}))
    } else {
        block_on(fresh.reopen(&id())).map(|output|json!({"kind":"reopened","id":output.receipt().id.as_str(),"digest":format!("{:?}",output.receipt().patch_digest),"validation_stdout":String::from_utf8(output.validation().stdout.clone()).unwrap(),"pid":std::process::id()}))
    };
    let value = match result {
        Ok(value) => value,
        Err(error) => json!({"kind":"refused","error":error.to_string(),"pid":std::process::id()}),
    };
    report(&root, &action, &value);
    if value["kind"] == "ack" && SystemEnv.var("TROGONAI_AGENT_CHILD_OUTPUT_HOLD").unwrap() == "1" {
        loop {
            std::thread::park();
        }
    }
}
#[test]
fn acked_capture_survives_actual_process_sigkill_and_a_fresh_registry_process() {
    let fixture = Fixture::new();
    fixture.edit(b"process retained\n");
    let before = fixture.parent_state();
    let mut writer = OwnedProcess::spawn(&fixture, "capture", true);
    let ack = writer.report();
    assert_eq!(ack["kind"], json!("ack"), "actual durable retention result: {ack}");
    assert_ne!(ack["pid"], json!(std::process::id()));
    writer.kill_and_reap();
    drop(writer);
    let mut reader = OwnedProcess::spawn(&fixture, "reopen", false);
    let reopened = reader.report();
    reader.finish();
    assert_eq!(
        reopened["kind"],
        json!("reopened"),
        "actual fresh process result: {reopened}"
    );
    assert_eq!(reopened["id"], ack["id"]);
    assert_eq!(reopened["digest"], ack["digest"]);
    assert_eq!(reopened["validation_stdout"], json!("validated"));
    assert_ne!(reopened["pid"], ack["pid"]);
    assert_eq!(fixture.parent_state(), before);
}
#[test]
fn parent_cannot_observe_a_report_until_its_publication_is_complete() {
    let fixture = Fixture::new();
    fixture.edit(b"process retained\n");
    let before = fixture.parent_state();
    let gate = "publish-window";
    let mut writer = OwnedProcess::spawn_gated(&fixture, "capture", false, Some(gate));
    let gate_dir = fixture.root.join(format!("report-gate-{gate}"));
    let end = Instant::now() + Duration::from_secs(10);
    while !gate_dir.join("created").exists() {
        assert!(Instant::now() < end, "owned report publication gate deadline");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !writer.report.exists(),
        "parent observed the process report before publication completed"
    );
    let staged = fixture.root.join("process-capture.json.incomplete");
    assert!(
        staged.is_file(),
        "publisher must be paused after creating its private report and before publishing it"
    );
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(gate_dir.join("resume"))
        .unwrap();
    let ack = writer.report();
    writer.finish();
    assert_eq!(ack["kind"], json!("ack"), "actual durable retention result: {ack}");
    assert_ne!(ack["pid"], json!(std::process::id()));
    assert!(!staged.exists(), "published report must not leave its staging name");
    assert_eq!(fixture.parent_state(), before);
}

#[path = "support/child_output_durable_fault.rs"]
mod fault;

#[test]
fn lost_native_publication_ack_reopens_exact_evidence_without_revalidating() {
    let fixture = Fixture::new();
    fixture.edit(b"lost ACK output\n");
    let mut request = fixture.request();
    let counter = fixture.root.join("validation-runs");
    request.validation = Command::new("/bin/sh")
        .arg("-c")
        .arg("printf x >> \"$TROGONAI_VALIDATION_COUNTER\"; printf validated")
        .with_only(BTreeMap::from([(
            "TROGONAI_VALIDATION_COUNTER".into(),
            counter.to_string_lossy().into_owned(),
        )]));
    let output = block_on(host().capture(request, CancelToken::new())).unwrap();
    assert_eq!(fs::read(&counter).unwrap(), b"x");
    let before = fixture.parent_state();
    let faults = Arc::new(fault::SyncFaults::default());
    faults.failures.store(1, Ordering::SeqCst);
    let faulty = ChildOutputRegistry::new(
        PrivateStore::new(Arc::new(fault::FaultyDirectory {
            inner: open_private_dir(&fixture.root.join("evidence")).unwrap(),
            faults: faults.clone(),
        })),
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        CancelToken::new(),
        registry_limits(),
    );
    let result = block_on(faulty.retain(id(), &output, policy()));
    assert_eq!(
        result,
        Err(OutputRegistryError::Indeterminate),
        "actual native write must lose its ACK after durable bytes, not succeed or disappear"
    );
    assert!(
        faults.renames.load(Ordering::SeqCst) > 0,
        "the fault requires a real native publication"
    );
    assert!(faults.syncs.load(Ordering::SeqCst) > 0);
    faults.failures.store(0, Ordering::SeqCst);
    drop(faulty);
    let fresh = registry(&fixture.root.join("evidence"), registry_limits());
    let reopened = block_on(fresh.reopen(&id())).unwrap();
    let retried = block_on(fresh.retain(id(), &output, policy())).unwrap();
    assert_eq!(reopened.receipt(), &retried);
    assert_eq!(reopened.patch(), output.patch());
    assert_eq!(reopened.validation().stdout, b"validated");
    assert_eq!(
        fs::read(&counter).unwrap(),
        b"x",
        "reopen and exact retry never rerun validation"
    );
    assert_eq!(fixture.parent_state(), before);
}

#[test]
fn each_reopened_instance_requires_fresh_host_integration_approval() {
    let fixture = Fixture::new();
    fixture.edit(b"retained approval\n");
    let native = host();
    let output = fixture.capture(&native);
    let original_authority = block_on(native.admit_integration(&fixture.parent, &output, output.digest())).unwrap();
    let before = fixture.parent_state();
    let receipt = ack(&fixture, &output);
    drop(original_authority);
    drop(output);
    let fresh = registry(&fixture.root.join("evidence"), registry_limits());
    let reopened = block_on(fresh.reopen(&id())).unwrap();
    assert!(matches!(
        block_on(fresh.apply(&native, &fixture.parent, &reopened, None)),
        Err(OutputRegistryError::AuthorityRequired)
    ));
    let fresh_authority =
        block_on(fresh.admit_integration(&native, &fixture.parent, &reopened, receipt.evidence_digest)).unwrap();
    drop(reopened);
    let again = block_on(fresh.reopen(&id())).unwrap();
    assert!(matches!(
        block_on(fresh.apply(&native, &fixture.parent, &again, Some(&fresh_authority))),
        Err(OutputRegistryError::AuthorityRequired)
    ));
    assert_eq!(fixture.parent_state(), before);
}
