//! Public native Git capture, review and explicit integration acceptance.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command as OsCommand;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures_executor::block_on;
use trogonai_harness_host::{CancelToken, Command, ExitStatus};
use trogonai_harness_host_native::child_output::{
    CaptureRequest, ChildOutput, ChildOutputError, ChildOutputLimits, GitRevision, NativeChildOutputs,
};
use trogonai_harness_types::ContentHash;

static NEXT: AtomicU64 = AtomicU64::new(0);
const GIT: &str = "/usr/bin/git";

fn limits() -> ChildOutputLimits {
    ChildOutputLimits {
        patch_bytes: 64 * 1024,
        process_output_bytes: 128 * 1024,
        wall_time: Duration::from_secs(3),
    }
}

fn host() -> NativeChildOutputs {
    NativeChildOutputs::new(GIT.into(), limits())
}

fn validation(script: &str) -> Command {
    Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .with_only(BTreeMap::new())
        .timeout(Duration::from_secs(1))
}

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    let result = OsCommand::new(GIT)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture",
        ])
        .current_dir(root)
        .args(args)
        .output()
        .expect("local Git fixture executable");
    assert!(result.status.success(), "fixture Git {args:?}: {result:?}");
    result.stdout
}

fn revision(root: &Path) -> String {
    String::from_utf8(git(root, &["rev-parse", "HEAD"]))
        .expect("Git object identity")
        .trim()
        .to_owned()
}

struct Fixture {
    root: PathBuf,
    parent: PathBuf,
    child: PathBuf,
    base: String,
}

impl Fixture {
    fn new() -> Self {
        let root = loop {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!("trogonai-child-output-{}-{sequence}", std::process::id()));
            match fs::create_dir(&root) {
                Ok(()) => break fs::canonicalize(root).expect("canonical fixture root"),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("fixture directory: {error}"),
            }
        };
        let parent = root.join("parent");
        let child = root.join("child");
        fs::create_dir(&parent).unwrap();
        git(&parent, &["init", "--initial-branch=parent"]);
        fs::write(parent.join("shared.txt"), b"base\n").unwrap();
        fs::write(parent.join("remove.txt"), b"remove me\n").unwrap();
        fs::write(parent.join("binary.dat"), b"\0base\xff").unwrap();
        fs::write(parent.join(".gitignore"), b"ignored/\n").unwrap();
        git(&parent, &["add", "."]);
        git(&parent, &["commit", "-m", "fixture base"]);
        let base = revision(&parent);
        git(
            &parent,
            &["worktree", "add", "--detach", child.to_str().unwrap(), &base],
        );
        assert_eq!(revision(&child), base, "real child base is established");
        assert_ne!(parent, child);
        Self {
            root,
            parent,
            child,
            base,
        }
    }

    fn request(&self) -> CaptureRequest {
        CaptureRequest {
            parent: self.parent.clone(),
            child: self.child.clone(),
            base: GitRevision::expected(&self.base),
            validation: validation("printf validated"),
        }
    }

    fn capture(&self, host: &NativeChildOutputs) -> ChildOutput {
        block_on(host.capture(self.request(), CancelToken::new()))
            .expect("host must capture real isolated child output, not a transcript claim")
    }

    fn edit(&self, bytes: &[u8]) {
        fs::write(self.child.join("shared.txt"), bytes).unwrap();
    }

    fn parent_state(&self) -> (String, Vec<u8>, Vec<u8>, Vec<u8>) {
        (
            revision(&self.parent),
            fs::read(self.parent.join(".git/index")).unwrap(),
            git(&self.parent, &["status", "--porcelain=v1", "--ignored", "-uall"]),
            fs::read(self.parent.join("shared.txt")).unwrap(),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).expect("remove only disposable fixture repository");
    }
}

#[test]
fn capture_binds_full_binary_patch_base_workspace_source_and_actual_validation() {
    let fixture = Fixture::new();
    fixture.edit(b"committed child\n");
    git(&fixture.child, &["commit", "-am", "child change"]);
    let source = revision(&fixture.child);
    fs::remove_file(fixture.child.join("remove.txt")).unwrap();
    fs::write(fixture.child.join("binary.dat"), b"\0changed\xfe").unwrap();
    git(&fixture.child, &["add", "-u"]);
    fixture.edit(b"unstaged child\n");
    let before = fixture.parent_state();
    let expected = git(
        &fixture.child,
        &[
            "diff",
            "--binary",
            "--full-index",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            &fixture.base,
            "--",
        ],
    );
    assert!(expected.windows(16).any(|bytes| bytes == b"GIT binary patch"));
    let output = fixture.capture(&host());
    assert_eq!(output.base().as_str(), fixture.base);
    assert_eq!(output.source_revision().as_str(), source);
    assert_eq!(output.workspace(), fixture.child);
    assert_eq!(output.patch(), expected);
    assert_eq!(output.digest(), ContentHash::of(&expected));
    assert_eq!(output.validation().patch_digest, output.digest());
    assert_eq!(output.validation().status, ExitStatus::Code(0));
    assert_eq!(output.validation().stdout, b"validated");
    assert!(output.validation().stderr.is_empty());
    assert_eq!(fixture.parent_state(), before);
}

#[test]
fn child_close_and_host_drop_retain_unapplied_patch_and_worktree() {
    let fixture = Fixture::new();
    fixture.edit(b"retained\n");
    let before = fixture.parent_state();
    let host = host();
    let output = fixture.capture(&host);
    let patch = output.patch().to_vec();
    block_on(host.close(&output)).expect("close retains unintegrated output");
    drop(host);
    assert_eq!(output.patch(), patch);
    assert!(!patch.is_empty());
    assert_eq!(fs::read(fixture.child.join("shared.txt")).unwrap(), b"retained\n");
    assert_eq!(revision(&fixture.child), fixture.base);
    assert_eq!(fixture.parent_state(), before);
}

#[test]
fn applying_without_explicit_authority_refuses_without_parent_effects() {
    let fixture = Fixture::new();
    fixture.edit(b"child\n");
    let host = host();
    let output = fixture.capture(&host);
    let before = fixture.parent_state();
    assert_eq!(
        block_on(host.apply(&fixture.parent, &output, None)).unwrap_err(),
        ChildOutputError::AuthorityRequired
    );
    assert_eq!(fixture.parent_state(), before);
}

#[test]
fn explicit_exact_review_applies_files_without_staging_committing_or_removing_child() {
    let fixture = Fixture::new();
    fixture.edit(b"reviewed\n");
    let host = host();
    let output = fixture.capture(&host);
    let before = fixture.parent_state();
    let refs = git(&fixture.parent, &["show-ref"]);
    let authority = block_on(host.admit_integration(&fixture.parent, &output, output.digest()))
        .expect("explicit trusted host admission");
    assert_eq!(fixture.parent_state(), before, "approval itself never applies");
    let receipt = block_on(host.apply(&fixture.parent, &output, Some(&authority)))
        .expect("exact approved patch applies through the real Git boundary");
    assert_eq!(receipt.output_digest, output.digest());
    assert_eq!(fs::read(fixture.parent.join("shared.txt")).unwrap(), b"reviewed\n");
    assert_eq!(revision(&fixture.parent), before.0);
    assert_eq!(fs::read(fixture.parent.join(".git/index")).unwrap(), before.1);
    assert_eq!(git(&fixture.parent, &["show-ref"]), refs);
    assert!(git(&fixture.parent, &["diff", "--cached"]).is_empty());
    assert_eq!(fs::read(fixture.child.join("shared.txt")).unwrap(), b"reviewed\n");
}

#[test]
fn approval_for_another_digest_is_a_typed_refusal() {
    let fixture = Fixture::new();
    fixture.edit(b"child\n");
    let host = host();
    let output = fixture.capture(&host);
    let before = fixture.parent_state();
    assert_eq!(
        block_on(host.admit_integration(&fixture.parent, &output, ContentHash::of(b"different output"))).unwrap_err(),
        ChildOutputError::AuthorityRequired
    );
    assert_eq!(fixture.parent_state(), before);
}

#[test]
fn approval_cannot_be_reused_for_a_different_parent_or_child_output() {
    let fixture = Fixture::new();
    let other = Fixture::new();
    fixture.edit(b"first\n");
    let host = host();
    let first = fixture.capture(&host);
    let authority = block_on(host.admit_integration(&fixture.parent, &first, first.digest())).unwrap();
    let other_before = other.parent_state();
    assert_eq!(
        block_on(host.apply(&other.parent, &first, Some(&authority))).unwrap_err(),
        ChildOutputError::AuthorityRequired
    );
    assert_eq!(other.parent_state(), other_before);
    fixture.edit(b"second\n");
    let second = fixture.capture(&host);
    let before = fixture.parent_state();
    assert_eq!(
        block_on(host.apply(&fixture.parent, &second, Some(&authority))).unwrap_err(),
        ChildOutputError::AuthorityRequired
    );
    assert_eq!(fixture.parent_state(), before);
}

#[test]
fn parent_head_change_after_approval_refuses_stale_base_without_reset() {
    let fixture = Fixture::new();
    fixture.edit(b"child\n");
    let host = host();
    let output = fixture.capture(&host);
    let authority = block_on(host.admit_integration(&fixture.parent, &output, output.digest())).unwrap();
    fs::write(fixture.parent.join("later.txt"), b"parent commit\n").unwrap();
    git(&fixture.parent, &["add", "later.txt"]);
    git(&fixture.parent, &["commit", "-m", "parent progressed"]);
    let before = fixture.parent_state();
    assert_eq!(
        block_on(host.apply(&fixture.parent, &output, Some(&authority))).unwrap_err(),
        ChildOutputError::StaleBase
    );
    assert_eq!(fixture.parent_state(), before);
    assert_eq!(fs::read(fixture.parent.join("later.txt")).unwrap(), b"parent commit\n");
    assert_eq!(fs::read(fixture.child.join("shared.txt")).unwrap(), b"child\n");
}

#[test]
fn parent_preimage_conflict_preserves_index_untracked_ignored_and_child_output() {
    let fixture = Fixture::new();
    fixture.edit(b"child\n");
    let host = host();
    let output = fixture.capture(&host);
    let authority = block_on(host.admit_integration(&fixture.parent, &output, output.digest())).unwrap();
    fs::write(fixture.parent.join("shared.txt"), b"parent staged\n").unwrap();
    git(&fixture.parent, &["add", "shared.txt"]);
    fs::write(fixture.parent.join("shared.txt"), b"parent unstaged\n").unwrap();
    fs::write(fixture.parent.join("untracked.txt"), b"keep untracked").unwrap();
    fs::create_dir(fixture.parent.join("ignored")).unwrap();
    fs::write(fixture.parent.join("ignored/keep"), b"keep ignored").unwrap();
    let before = fixture.parent_state();
    assert_eq!(
        block_on(host.apply(&fixture.parent, &output, Some(&authority))).unwrap_err(),
        ChildOutputError::Conflict
    );
    assert_eq!(fixture.parent_state(), before);
    assert_eq!(
        fs::read(fixture.parent.join("untracked.txt")).unwrap(),
        b"keep untracked"
    );
    assert_eq!(fs::read(fixture.parent.join("ignored/keep")).unwrap(), b"keep ignored");
    assert_eq!(fs::read(fixture.child.join("shared.txt")).unwrap(), b"child\n");
}

#[test]
fn conflicting_children_cannot_overwrite_an_already_integrated_preimage() {
    let fixture = Fixture::new();
    let second_path = fixture.root.join("second-child");
    git(
        &fixture.parent,
        &[
            "worktree",
            "add",
            "--detach",
            second_path.to_str().unwrap(),
            &fixture.base,
        ],
    );
    fixture.edit(b"first\n");
    fs::write(second_path.join("shared.txt"), b"second\n").unwrap();
    let host = host();
    let first = fixture.capture(&host);
    let mut request = fixture.request();
    request.child = second_path.clone();
    let second = block_on(host.capture(request, CancelToken::new())).unwrap();
    let first_authority = block_on(host.admit_integration(&fixture.parent, &first, first.digest())).unwrap();
    let second_authority = block_on(host.admit_integration(&fixture.parent, &second, second.digest())).unwrap();
    block_on(host.apply(&fixture.parent, &first, Some(&first_authority))).unwrap();
    let before = fixture.parent_state();
    assert_eq!(
        block_on(host.apply(&fixture.parent, &second, Some(&second_authority))).unwrap_err(),
        ChildOutputError::Conflict
    );
    assert_eq!(fixture.parent_state(), before);
    assert_eq!(fs::read(second_path.join("shared.txt")).unwrap(), b"second\n");
}

fn assert_capture_refusal(fixture: &Fixture, expected: ChildOutputError) {
    let before = fixture.parent_state();
    assert_eq!(
        block_on(host().capture(fixture.request(), CancelToken::new())).unwrap_err(),
        expected
    );
    assert_eq!(fixture.parent_state(), before);
}

#[test]
fn untracked_child_files_are_refused_instead_of_silently_omitted() {
    let fixture = Fixture::new();
    fixture.edit(b"tracked\n");
    fs::write(fixture.child.join("untracked.txt"), b"must retain").unwrap();
    assert_capture_refusal(&fixture, ChildOutputError::UnsupportedOutput);
    assert_eq!(fs::read(fixture.child.join("untracked.txt")).unwrap(), b"must retain");
}

#[test]
fn ignored_child_files_are_refused_instead_of_silently_omitted() {
    let fixture = Fixture::new();
    fixture.edit(b"tracked\n");
    fs::create_dir(fixture.child.join("ignored")).unwrap();
    fs::write(fixture.child.join("ignored/artifact"), b"must retain").unwrap();
    assert_capture_refusal(&fixture, ChildOutputError::UnsupportedOutput);
    assert_eq!(
        fs::read(fixture.child.join("ignored/artifact")).unwrap(),
        b"must retain"
    );
}

#[test]
fn tracked_symlink_output_cannot_escape_the_workspace() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside");
    fs::write(&outside, b"outside stays").unwrap();
    fs::remove_file(fixture.child.join("shared.txt")).unwrap();
    symlink(&outside, fixture.child.join("shared.txt")).unwrap();
    git(&fixture.child, &["add", "shared.txt"]);
    assert_capture_refusal(&fixture, ChildOutputError::UnsafePath);
    assert_eq!(fs::read(&outside).unwrap(), b"outside stays");
}

#[test]
fn symlinked_workspace_is_refused_before_validation_runs() {
    let fixture = Fixture::new();
    fixture.edit(b"child\n");
    let alias = fixture.root.join("child-alias");
    symlink(&fixture.child, &alias).unwrap();
    let mut request = fixture.request();
    request.child = alias;
    request.validation = validation("printf ran > validation-ran");
    assert_eq!(
        block_on(host().capture(request, CancelToken::new())).unwrap_err(),
        ChildOutputError::UnsafePath
    );
    assert!(!fixture.child.join("validation-ran").exists());
}

#[test]
fn same_workspace_and_foreign_repository_are_not_child_isolation() {
    let fixture = Fixture::new();
    let other = Fixture::new();
    for child in [&fixture.parent, &other.child] {
        let mut request = fixture.request();
        request.child = child.clone();
        assert_eq!(
            block_on(host().capture(request, CancelToken::new())).unwrap_err(),
            ChildOutputError::UnsafePath
        );
    }
}

#[test]
fn parent_symlink_substitution_after_approval_cannot_write_outside() {
    let fixture = Fixture::new();
    fixture.edit(b"child\n");
    let host = host();
    let output = fixture.capture(&host);
    let authority = block_on(host.admit_integration(&fixture.parent, &output, output.digest())).unwrap();
    let outside = fixture.root.join("outside");
    fs::write(&outside, b"untouched").unwrap();
    fs::remove_file(fixture.parent.join("shared.txt")).unwrap();
    symlink(&outside, fixture.parent.join("shared.txt")).unwrap();
    assert_eq!(
        block_on(host.apply(&fixture.parent, &output, Some(&authority))).unwrap_err(),
        ChildOutputError::UnsafePath
    );
    assert_eq!(fs::read(&outside).unwrap(), b"untouched");
    assert!(
        fs::symlink_metadata(fixture.parent.join("shared.txt"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn oversized_patch_is_refused_without_a_truncated_success_artifact() {
    let fixture = Fixture::new();
    fixture.edit(&vec![b'x'; 8192]);
    let host = NativeChildOutputs::new(
        GIT.into(),
        ChildOutputLimits {
            patch_bytes: 64,
            ..limits()
        },
    );
    let before = fixture.parent_state();
    assert_eq!(
        block_on(host.capture(fixture.request(), CancelToken::new())).unwrap_err(),
        ChildOutputError::PatchLimit
    );
    assert_eq!(fixture.parent_state(), before);
    assert_eq!(fs::metadata(fixture.child.join("shared.txt")).unwrap().len(), 8192);
}

#[test]
fn actual_failed_validation_is_retained_and_cannot_admit_integration() {
    let fixture = Fixture::new();
    fixture.edit(b"child\n");
    let mut request = fixture.request();
    request.validation = validation("printf claimed-success; printf actual-failure >&2; exit 9");
    let host = host();
    let output = block_on(host.capture(request, CancelToken::new())).expect("failed validation remains reviewable");
    assert_eq!(output.validation().status, ExitStatus::Code(9));
    assert_eq!(output.validation().stdout, b"claimed-success");
    assert_eq!(output.validation().stderr, b"actual-failure");
    assert_eq!(
        block_on(host.admit_integration(&fixture.parent, &output, output.digest())).unwrap_err(),
        ChildOutputError::ValidationRejected
    );
    assert_eq!(fs::read(fixture.parent.join("shared.txt")).unwrap(), b"base\n");
}

#[test]
fn validation_mutating_the_output_cannot_attest_the_earlier_patch() {
    let fixture = Fixture::new();
    fixture.edit(b"before validation\n");
    let mut request = fixture.request();
    request.validation = validation("printf changed > shared.txt");
    assert_eq!(
        block_on(host().capture(request, CancelToken::new())).unwrap_err(),
        ChildOutputError::ValidationRejected
    );
    assert_eq!(fs::read(fixture.parent.join("shared.txt")).unwrap(), b"base\n");
}

#[test]
fn validation_sees_only_approved_environment_and_the_child_working_directory() {
    let fixture = Fixture::new();
    fixture.edit(b"child\n");
    let mut request = fixture.request();
    request.validation = validation(
        "test -z \"${HOME+x}\" && test -z \"${GIT_DIR+x}\" && test \"$APPROVED_MARKER\" = allowed && test \"$(cat shared.txt)\" = child && printf approved",
    );
    request
        .validation
        .env
        .insert("APPROVED_MARKER".into(), "allowed".into());
    let output = block_on(host().capture(request, CancelToken::new())).unwrap();
    assert_eq!(output.validation().status, ExitStatus::Code(0));
    assert_eq!(output.validation().stdout, b"approved");
}

#[test]
fn inherited_validation_environment_is_a_typed_refusal() {
    let fixture = Fixture::new();
    fixture.edit(b"child\n");
    let mut request = fixture.request();
    request.validation = Command::new("/bin/true");
    assert_eq!(
        block_on(host().capture(request, CancelToken::new())).unwrap_err(),
        ChildOutputError::UnsafeEnvironment
    );
}

#[test]
fn git_subprocesses_also_clear_the_parent_environment() {
    let fixture = Fixture::new();
    fixture.edit(b"child\n");
    let wrapper = fixture.root.join("approved-git");
    fs::write(
        &wrapper,
        b"#!/bin/sh\nif test -n \"${HOME+x}\"; then exit 71; fi\nexec /usr/bin/git \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    let output = fixture.capture(&NativeChildOutputs::new(wrapper, limits()));
    assert!(!output.patch().is_empty());
    assert_eq!(output.validation().status, ExitStatus::Code(0));
}

#[test]
fn validation_output_overflow_is_bounded_and_never_accepted_as_complete() {
    let fixture = Fixture::new();
    fixture.edit(b"child\n");
    let mut request = fixture.request();
    request.validation = validation("while :; do printf overflowing-output >&2; done");
    let host = NativeChildOutputs::new(
        GIT.into(),
        ChildOutputLimits {
            process_output_bytes: 4096,
            ..limits()
        },
    );
    let started = Instant::now();
    assert_eq!(
        block_on(host.capture(request, CancelToken::new())).unwrap_err(),
        ChildOutputError::OutputLimit
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(fs::read(fixture.parent.join("shared.txt")).unwrap(), b"base\n");
}

#[test]
fn operation_deadline_terminates_validation_and_retains_child_output() {
    let fixture = Fixture::new();
    fixture.edit(b"child\n");
    let mut request = fixture.request();
    request.validation = validation("sleep 30; printf late > late-effect").timeout(Duration::from_secs(30));
    let host = NativeChildOutputs::new(
        GIT.into(),
        ChildOutputLimits {
            wall_time: Duration::from_millis(200),
            ..limits()
        },
    );
    let started = Instant::now();
    assert_eq!(
        block_on(host.capture(request, CancelToken::new())).unwrap_err(),
        ChildOutputError::TimedOut
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(!fixture.child.join("late-effect").exists());
    assert_eq!(fs::read(fixture.child.join("shared.txt")).unwrap(), b"child\n");
}

#[test]
fn cancellation_refuses_capture_without_deleting_unintegrated_work() {
    let fixture = Fixture::new();
    fixture.edit(b"child\n");
    let cancel = CancelToken::new();
    cancel.cancel();
    let mut request = fixture.request();
    request.validation = validation("printf ran > validation-ran");
    assert_eq!(
        block_on(host().capture(request, cancel)).unwrap_err(),
        ChildOutputError::Cancelled
    );
    assert!(!fixture.child.join("validation-ran").exists());
    assert_eq!(fs::read(fixture.child.join("shared.txt")).unwrap(), b"child\n");
    assert_eq!(fs::read(fixture.parent.join("shared.txt")).unwrap(), b"base\n");
}

#[test]
fn concurrent_mutation_after_multifile_apply_is_indeterminate_without_rollback() {
    let fixture = Fixture::new();
    fixture.edit(b"reviewed first\n");
    fs::write(fixture.child.join("remove.txt"), b"reviewed second\n").unwrap();
    let wrapper = fixture.root.join("concurrent-git");
    fs::write(
        &wrapper,
        b"#!/bin/sh\napply=0\ncheck=0\nfor arg do\n  case \"$arg\" in\n    apply) apply=1 ;;\n    --check) check=1 ;;\n  esac\ndone\nif test \"$apply:$check\" = 1:0; then\n  /usr/bin/git \"$@\" || exit $?\n  printf 'concurrent parent write\\n' > shared.txt\n  exit 0\nfi\nexec /usr/bin/git \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    let host = NativeChildOutputs::new(wrapper, limits());
    let output = fixture.capture(&host);
    let patch = output.patch().to_vec();
    let before = fixture.parent_state();
    let authority = block_on(host.admit_integration(&fixture.parent, &output, output.digest())).unwrap();
    let result = block_on(host.apply(&fixture.parent, &output, Some(&authority)));

    assert_eq!(
        fs::read(fixture.parent.join("shared.txt")).unwrap(),
        b"concurrent parent write\n",
        "the concurrent write actually occurred and must never be reset"
    );
    assert_eq!(
        fs::read(fixture.parent.join("remove.txt")).unwrap(),
        b"reviewed second\n",
        "the real Git apply changed the second file before interference"
    );
    assert_eq!(revision(&fixture.parent), before.0);
    assert_eq!(fs::read(fixture.parent.join(".git/index")).unwrap(), before.1);
    assert_eq!(output.patch(), patch);
    assert_eq!(fs::read(fixture.child.join("shared.txt")).unwrap(), b"reviewed first\n");
    assert_eq!(
        fs::read(fixture.child.join("remove.txt")).unwrap(),
        b"reviewed second\n"
    );
    assert_eq!(
        result.expect_err("a zero Git exit cannot attest a concurrently changed postimage"),
        ChildOutputError::IndeterminateMutation
    );
}

#[test]
fn unregistered_copy_of_a_worktree_pointer_is_refused() {
    let fixture = Fixture::new();
    let unregistered = fixture.root.join("unregistered");
    fs::create_dir(&unregistered).unwrap();
    for name in [".git", ".gitignore", "shared.txt", "remove.txt", "binary.dat"] {
        fs::copy(fixture.child.join(name), unregistered.join(name)).unwrap();
    }
    fs::write(unregistered.join("shared.txt"), b"unregistered output\n").unwrap();
    let mut request = fixture.request();
    request.child = unregistered.clone();
    let result = block_on(host().capture(request, CancelToken::new()));
    assert_eq!(fs::read(fixture.child.join("shared.txt")).unwrap(), b"base\n");
    assert_eq!(
        fs::read(unregistered.join("shared.txt")).unwrap(),
        b"unregistered output\n"
    );
    assert!(
        matches!(result, Err(ChildOutputError::UnsafePath)),
        "the Git registration backlink must bind the selected workspace: {result:?}"
    );
}

#[test]
fn untracked_parent_attributes_cannot_execute_repository_clean_filters() {
    let fixture = Fixture::new();
    fixture.edit(b"child\n");
    fs::write(fixture.parent.join("shared.txt"), b"parent own edit\n").unwrap();
    fs::write(fixture.parent.join(".gitattributes"), b"shared.txt filter=unapproved\n").unwrap();
    git(
        &fixture.parent,
        &["config", "filter.unapproved.clean", "printf ran > filter-ran; /bin/cat"],
    );
    let index = fs::read(fixture.parent.join(".git/index")).unwrap();
    assert!(!fixture.parent.join("filter-ran").exists());
    let result = block_on(host().capture(fixture.request(), CancelToken::new()));
    assert_eq!(fs::read(fixture.parent.join(".git/index")).unwrap(), index);
    assert_eq!(
        fs::read(fixture.parent.join("shared.txt")).unwrap(),
        b"parent own edit\n"
    );
    assert!(
        !fixture.parent.join("filter-ran").exists(),
        "capture must refuse attributes before Git can run an unadmitted clean filter"
    );
    assert_eq!(result.unwrap_err(), ChildOutputError::UnsupportedRepository);
}

#[test]
fn a_filter_introduced_after_inspection_cannot_execute_during_capture() {
    let fixture = Fixture::new();
    fixture.edit(b"reviewed child\n");
    let wrapper = fixture.root.join("late-filter-git");
    fs::write(
        &wrapper,
        b"#!/bin/sh\ndiff=0\nfor arg do\n  case \"$arg\" in\n    diff) diff=1 ;;\n  esac\ndone\nif test \"$diff\" = 1 && test -d .git && ! test -e late-filter-injected; then\n  /usr/bin/git config --file \"$PWD/.git/config\" filter.late.clean 'printf ran > filter-ran; /bin/cat' || exit $?\n  printf 'shared.txt filter=late\\n' > .gitattributes\n  printf 'concurrent parent write\\n' > shared.txt\n  printf injected > late-filter-injected\nfi\nexec /usr/bin/git \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    let before = fixture.parent_state();
    let host = NativeChildOutputs::new(wrapper, limits());
    let result = block_on(host.capture(fixture.request(), CancelToken::new()));
    assert!(fixture.parent.join("late-filter-injected").exists());
    assert_eq!(
        fs::read(fixture.parent.join("shared.txt")).unwrap(),
        b"concurrent parent write\n"
    );
    assert_eq!(revision(&fixture.parent), before.0);
    assert_eq!(fs::read(fixture.parent.join(".git/index")).unwrap(), before.1);
    assert_eq!(fs::read(fixture.child.join("shared.txt")).unwrap(), b"reviewed child\n");
    assert!(result.is_err(), "interference cannot admit child output");
    assert!(
        !fixture.parent.join("filter-ran").exists(),
        "a newly configured driver must not bypass execution suppression after inspection"
    );
}

/// A partial clone whose trees were fetched to fill in the working trees and
/// then dropped again, as a clone made with `--filter=tree:0` leaves them:
/// listing the base commit's tree is a lazy fetch through whatever transport
/// the repository's config names.
struct PartialClone {
    // Owns the directory everything below lives in, and removes it.
    _scratch: Fixture,
    root: PathBuf,
    parent: PathBuf,
    child: PathBuf,
    base: String,
    fetched: PathBuf,
}

impl PartialClone {
    fn new() -> Self {
        let scratch = Fixture::new();
        let root = scratch.root.clone();
        let origin = root.join("origin");
        let parent = root.join("partial-parent");
        let child = root.join("partial-child");
        fs::create_dir_all(origin.join("dir")).unwrap();
        git(&origin, &["init", "--initial-branch=origin"]);
        fs::write(origin.join("dir/shared.txt"), b"base\n").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-m", "partial base"]);
        git(&origin, &["config", "uploadpack.allowFilter", "true"]);
        let base = revision(&origin);
        git(
            &root,
            &[
                "-c",
                "protocol.file.allow=always",
                "clone",
                "--filter=tree:0",
                "--no-checkout",
                &format!("file://{}", origin.display()),
                parent.to_str().unwrap(),
            ],
        );
        let packs = parent.join(".git/objects/pack");
        let cloned: Vec<_> = fs::read_dir(&packs)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        git(
            &parent,
            &[
                "worktree",
                "add",
                "--no-checkout",
                "--detach",
                child.to_str().unwrap(),
                &base,
            ],
        );
        for tree in [&parent, &child] {
            git(tree, &["-c", "protocol.file.allow=always", "read-tree", "HEAD"]);
            fs::create_dir_all(tree.join("dir")).unwrap();
            fs::write(tree.join("dir/shared.txt"), b"base\n").unwrap();
            git(tree, &["update-index", "--refresh"]);
        }
        fs::write(child.join("dir/shared.txt"), b"child\n").unwrap();
        for pack in fs::read_dir(&packs).unwrap() {
            let pack = pack.unwrap().path();
            if !cloned.contains(&pack) {
                fs::remove_file(pack).unwrap();
            }
        }
        let fetched = root.join("fetched");
        let uploadpack = root.join("uploadpack");
        fs::write(
            &uploadpack,
            format!("#!/bin/sh\nprintf fetched > '{}'\nexit 1\n", fetched.display()),
        )
        .unwrap();
        fs::set_permissions(&uploadpack, fs::Permissions::from_mode(0o700)).unwrap();
        git(
            &parent,
            &["config", "remote.origin.uploadpack", uploadpack.to_str().unwrap()],
        );
        git(&parent, &["config", "protocol.file.allow", "always"]);
        Self {
            _scratch: scratch,
            root,
            parent,
            child,
            base,
            fetched,
        }
    }

    fn request(&self) -> CaptureRequest {
        CaptureRequest {
            parent: self.parent.clone(),
            child: self.child.clone(),
            base: GitRevision::expected(&self.base),
            validation: validation("printf validated"),
        }
    }
}

#[test]
fn capture_from_a_partial_clone_fetches_nothing_where_git_ignores_the_lazy_fetch_switch() {
    let fixture = PartialClone::new();
    // Git before 2.44 has no `GIT_NO_LAZY_FETCH`; this git behaves like one.
    let older_git = fixture.root.join("older-git");
    fs::write(
        &older_git,
        b"#!/bin/sh\nunset GIT_NO_LAZY_FETCH\nexec /usr/bin/git \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&older_git, fs::Permissions::from_mode(0o700)).unwrap();
    let host = NativeChildOutputs::new(older_git, limits());
    let result = block_on(host.capture(fixture.request(), CancelToken::new()));
    assert!(
        !fixture.fetched.exists(),
        "capture must not reach the transport a partial clone's config names"
    );
    assert!(
        result.is_err(),
        "a base tree that is not here cannot be captured against"
    );
}
