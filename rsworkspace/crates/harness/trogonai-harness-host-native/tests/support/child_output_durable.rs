//! Real isolated Git output fixtures for durable evidence contracts.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command as OsCommand;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_executor::block_on;
use std::sync::Arc;
use trogonai_harness_host::{CancelToken, Command};
use trogonai_harness_host_native::child_output::{
    CaptureRequest, ChildOutput, ChildOutputLimits, GitRevision, NativeChildOutputs,
};

static NEXT: AtomicU64 = AtomicU64::new(0);
const GIT: &str = "/usr/bin/git";

pub fn limits() -> ChildOutputLimits {
    ChildOutputLimits {
        patch_bytes: 64 * 1024,
        process_output_bytes: 128 * 1024,
        wall_time: Duration::from_secs(3),
    }
}

pub fn host() -> NativeChildOutputs {
    NativeChildOutputs::new(GIT.into(), limits())
}

pub fn validation(script: &str) -> Command {
    Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .with_only(BTreeMap::new())
        .timeout(Duration::from_secs(1))
}

pub fn git(root: &Path, args: &[&str]) -> Vec<u8> {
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

pub fn revision(root: &Path) -> String {
    String::from_utf8(git(root, &["rev-parse", "HEAD"]))
        .expect("Git object identity")
        .trim()
        .to_owned()
}

pub struct Fixture {
    pub root: PathBuf,
    pub parent: PathBuf,
    pub child: PathBuf,
    pub base: String,
}

impl Fixture {
    pub fn new() -> Self {
        let root = loop {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!("trogonai-child-output-{}-{sequence}", std::process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&root) {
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
        fs::DirBuilder::new().mode(0o700).create(root.join("evidence")).unwrap();
        Self {
            root,
            parent,
            child,
            base,
        }
    }

    pub fn request(&self) -> CaptureRequest {
        CaptureRequest {
            parent: self.parent.clone(),
            child: self.child.clone(),
            base: GitRevision::expected(&self.base),
            validation: validation("printf validated"),
        }
    }

    pub fn capture(&self, host: &NativeChildOutputs) -> ChildOutput {
        block_on(host.capture(self.request(), CancelToken::new()))
            .expect("host must capture real isolated child output, not a transcript claim")
    }

    pub fn edit(&self, bytes: &[u8]) {
        fs::write(self.child.join("shared.txt"), bytes).unwrap();
    }

    pub fn parent_state(&self) -> (String, Vec<u8>, Vec<u8>, Vec<u8>) {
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

pub fn registry(
    path: &Path,
    limits: trogonai_harness_host_native::child_output::durable::OutputRegistryLimits,
) -> trogonai_harness_host_native::child_output::durable::ChildOutputRegistry {
    trogonai_harness_host_native::child_output::durable::ChildOutputRegistry::new(
        trogonai_harness_host::private_state::PrivateStore::new(
            trogonai_harness_host_native::open_private_dir(path).unwrap(),
        ),
        Arc::new(trogonai_harness_host_native::SystemClock::new()),
        Arc::new(trogonai_harness_host_native::BlockingTimer),
        CancelToken::new(),
        limits,
    )
}
pub fn registry_limits() -> trogonai_harness_host_native::child_output::durable::OutputRegistryLimits {
    trogonai_harness_host_native::child_output::durable::OutputRegistryLimits::new(
        512 * 1024,
        8,
        2 * 1024 * 1024,
        Duration::from_secs(3),
    )
    .unwrap()
}
