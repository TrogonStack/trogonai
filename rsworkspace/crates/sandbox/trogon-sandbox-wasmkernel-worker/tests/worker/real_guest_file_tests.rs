//! Files in a real guest, through the worker. Every name here is one a careless script would trip over.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use trogon_sandbox_contract::{
    FileKind, FileOpErrorKind, FileOpResponse, FilePresence, LeaseError, ReadFileResponse, WriteFilesResponse,
};

use crate::constants::NAMES;
use crate::host_program::real;
use crate::support::{Fixture, Granted, TestResult, Worker, completed};

struct Guest {
    nats: Fixture,
    lease: Granted,
    _worker: Worker,
}

impl Guest {
    async fn start() -> TestResult<Self> {
        let nats = Fixture::start().await?;
        let worker = nats.worker(real()?).await?;
        let lease = nats.lease(&worker, "files", json!({})).await?;
        Ok(Self {
            nats,
            lease,
            _worker: worker,
        })
    }

    async fn op(&self, op: &str, mut fields: Value) -> TestResult<FileOpResponse> {
        if let Some(fields) = fields.as_object_mut() {
            fields.insert("op".into(), op.into());
        }
        self.nats.verb(&self.lease, "file_op", json!({ "op": fields })).await
    }

    async fn write(&self, path: &str, content: &[u8]) -> TestResult<WriteFilesResponse> {
        let files = json!({"files": [{"path": path, "content": content}]});
        self.nats.verb(&self.lease, "write_files", files).await
    }

    async fn read(&self, path: &str) -> TestResult<ReadFileResponse> {
        self.nats.verb(&self.lease, "read_file", json!({ "path": path })).await
    }

    /// The stdout of a script run as root.
    async fn sh(&self, script: &str) -> TestResult<String> {
        let body = json!({"command": ["sh", "-c", script], "run_as_user": "root"});
        Ok(completed(self.nats.verb(&self.lease, "run_command", body).await?)?.1)
    }
}

fn failed(response: &FileOpResponse) -> Option<FileOpErrorKind> {
    match response {
        FileOpResponse::Failed { kind, .. } => Some(*kind),
        _ => None,
    }
}

#[tokio::test]
#[ignore = "needs a wasmkernel kernel set and the built host: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
async fn any_name_is_only_a_name() -> TestResult {
    let guest = Guest::start().await?;
    let content: Vec<u8> = (0..=255).cycle().take(100_000).collect();
    for (n, name) in NAMES.into_iter().enumerate() {
        let path = format!("dir/{name}");
        assert_eq!(
            guest.write(&path, &content).await?,
            WriteFilesResponse::Written,
            "{name}"
        );
        assert_eq!(
            guest.read(&path).await?,
            ReadFileResponse::Content { data: content.clone() },
            "{name}"
        );
        match guest.op("stat", json!({ "path": path })).await? {
            FileOpResponse::Stat { stat } => {
                assert_eq!((stat.path.as_str(), stat.name.as_str()), (path.as_str(), name));
                assert_eq!(
                    (stat.kind, stat.size, stat.mode),
                    (FileKind::File, 100_000, Some(0o644))
                );
            }
            other => return Err(format!("{name}: {other:?}").into()),
        }
        let to = format!("moved/{n}/{name}");
        guest
            .op("mkdir", json!({"path": format!("moved/{n}"), "parents": true}))
            .await?;
        assert_eq!(
            guest.op("rename", json!({"from": path, "to": to})).await?,
            FileOpResponse::Renamed
        );
        assert_eq!(guest.read(&path).await?, ReadFileResponse::NotFound, "{name}");
        assert_eq!(
            guest.op("rename", json!({"from": to, "to": path})).await?,
            FileOpResponse::Renamed
        );
    }
    let FileOpResponse::Listing { entries, truncated } = guest.op("list", json!({"path": "dir"})).await? else {
        return Err("no listing".into());
    };
    let mut listed: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
    let mut names = NAMES;
    listed.sort_unstable();
    names.sort_unstable();
    assert_eq!(listed, names);
    assert!(!truncated.is_truncated());
    for name in NAMES {
        let removed = guest.op("remove", json!({"path": format!("dir/{name}")})).await?;
        let existed = FilePresence::Present;
        assert_eq!(removed, FileOpResponse::Removed { existed }, "{name}");
    }
    assert_eq!(guest.sh("ls -A /home/user/dir").await?, "");
    Ok(())
}

#[tokio::test]
#[ignore = "needs a wasmkernel kernel set and the built host: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
async fn what_is_not_there_or_not_allowed_is_told_apart() -> TestResult {
    let guest = Guest::start().await?;
    guest
        .sh("mkdir -p /srv/closed && echo x > /srv/closed/f && chmod 700 /srv/closed && ln -s nowhere /tmp/broken")
        .await?;
    guest.write("full/file", b"x").await?;
    for op in ["stat", "read", "checksum", "list"] {
        let missing = guest.op(op, json!({"path": "missing"})).await?;
        assert_eq!(missing, FileOpResponse::NotFound { path: "missing".into() }, "{op}");
        let closed = guest.op(op, json!({"path": "/srv/closed/f"})).await?;
        assert_eq!(
            failed(&closed),
            Some(FileOpErrorKind::PermissionDenied),
            "{op}: {closed:?}"
        );
    }
    for (op, fields, kind) in [
        ("read", json!({"path": "full"}), FileOpErrorKind::IsADirectory),
        ("list", json!({"path": "full/file"}), FileOpErrorKind::NotADirectory),
        ("mkdir", json!({"path": "full/file"}), FileOpErrorKind::AlreadyExists),
        ("remove", json!({"path": "full"}), FileOpErrorKind::DirectoryNotEmpty),
        ("remove", json!({"path": "/"}), FileOpErrorKind::InvalidPath),
        (
            "remove",
            json!({"path": "/srv/closed/f"}),
            FileOpErrorKind::PermissionDenied,
        ),
        (
            "rename",
            json!({"from": "full/file", "to": "full"}),
            FileOpErrorKind::AlreadyExists,
        ),
        ("read", json!({"path": "/dev/zero"}), FileOpErrorKind::InvalidRequest),
        (
            "write",
            json!({"path": "/etc/passwd", "data": STANDARD.encode("x"), "truncate": true}),
            FileOpErrorKind::PermissionDenied,
        ),
    ] {
        let response = guest.op(op, fields.clone()).await?;
        assert_eq!(failed(&response), Some(kind), "{op} {fields}: {response:?}");
    }
    let absent = guest.op("remove", json!({"path": "missing"})).await?;
    assert_eq!(
        absent,
        FileOpResponse::Removed {
            existed: FilePresence::Absent
        }
    );
    assert_eq!(guest.read("/tmp/broken").await?, ReadFileResponse::NotFound);
    for path in ["full", "/srv/closed/f"] {
        let denied = guest.read(path).await?;
        assert!(
            matches!(denied, ReadFileResponse::Denied(LeaseError::Backend { .. })),
            "{path}: {denied:?}"
        );
    }
    assert!(matches!(
        guest.write("/etc/passwd", b"x").await?,
        WriteFilesResponse::Denied(_)
    ));
    let searched = guest.op("search", json!({"path": "full", "pattern": "x"})).await?;
    assert!(matches!(searched, FileOpResponse::Unsupported { .. }), "{searched:?}");
    Ok(())
}

#[tokio::test]
#[ignore = "needs a wasmkernel kernel set and the built host: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
async fn parts_of_a_file_are_read_written_hashed_and_edited() -> TestResult {
    let guest = Guest::start().await?;
    let data = |text: &str| STANDARD.encode(text);
    let write = guest
        .op("write", json!({"path": "f", "data": data("0123456789"), "mode": 0o600}))
        .await?;
    assert_eq!(write, FileOpResponse::Written { bytes: 10, size: 10 });
    let write = guest
        .op("write", json!({"path": "f", "data": data("ab"), "offset": 4}))
        .await?;
    assert_eq!(write, FileOpResponse::Written { bytes: 2, size: 10 });
    let write = guest
        .op("write", json!({"path": "f", "data": data("z"), "offset": 12}))
        .await?;
    assert_eq!(write, FileOpResponse::Written { bytes: 1, size: 13 });
    match guest
        .op("read", json!({"path": "f", "offset": 3, "length": 100, "max_bytes": 4}))
        .await?
    {
        FileOpResponse::Content {
            data,
            total_size,
            eof,
            truncated,
            ..
        } => {
            assert_eq!(
                (STANDARD.decode(data.as_str())?.as_slice(), total_size),
                (b"3ab6".as_slice(), 13)
            );
            assert!(!eof.reached_end() && truncated.is_truncated());
        }
        other => return Err(format!("{other:?}").into()),
    }
    match guest.op("read", json!({"path": "f", "offset": u64::MAX})).await? {
        FileOpResponse::Content { data, eof, .. } => assert!(data.as_str().is_empty() && eof.reached_end()),
        other => return Err(format!("{other:?}").into()),
    }
    let sum = guest
        .sh("dd if=/home/user/f bs=1 skip=2 count=5 2>/dev/null | sha256sum | cut -d' ' -f1")
        .await?;
    match guest
        .op("checksum", json!({"path": "f", "offset": 2, "length": 5}))
        .await?
    {
        FileOpResponse::Checksum {
            sha256,
            bytes,
            total_size,
        } => assert_eq!((sha256.as_str(), bytes, total_size), (sum.trim(), 5, 13)),
        other => return Err(format!("{other:?}").into()),
    }

    guest.write("text", "one two two\n".as_bytes()).await?;
    guest
        .sh("chmod 640 /home/user/text; ln -s text /home/user/link")
        .await?;
    let edit = json!({"path": "link", "find": "two", "replace": "2", "expected_occurrences": 2});
    assert_eq!(
        guest.op("edit", edit.clone()).await?,
        FileOpResponse::Edited {
            occurrences: 2,
            size: 8
        }
    );
    let again = guest.op("edit", edit).await?;
    assert_eq!(
        again,
        FileOpResponse::EditRejected {
            occurrences: 0,
            expected: 2
        }
    );
    assert_eq!(
        guest
            .sh("cd /home/user; cat text; stat -c '%a %U %N' text link f; ls -A | grep edit")
            .await?,
        "one 2 2\n640 user text\n777 root 'link' -> 'text'\n600 user f\n"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs a wasmkernel kernel set and the built host: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
async fn large_files_and_trees_come_whole_or_say_that_they_do_not() -> TestResult {
    let guest = Guest::start().await?;
    // More than one stdin of the host holds.
    let large: Vec<u8> = (0..=250).cycle().take((16 << 20) + 1000).collect();
    assert_eq!(guest.write("large", &large).await?, WriteFilesResponse::Written);
    match guest.read("large").await? {
        ReadFileResponse::Content { data } => assert!(data == large, "{} bytes", data.len()),
        other => return Err(format!("{other:?}").into()),
    }
    guest.sh("rm /home/user/large; truncate -s 33M /tmp/larger; cd /tmp; mkdir -p t/a/b; seq 1 300 | sed 's|^|t/a/|' | xargs touch").await?;
    let refused = guest.read("/tmp/larger").await?;
    assert!(
        matches!(refused, ReadFileResponse::Denied(LeaseError::FileTooLargeForTransport { bytes, .. }) if bytes == 33 << 20),
        "{refused:?}"
    );
    for (fields, count, cut) in [
        (json!({"path": "/tmp/t"}), 1, false),
        (json!({"path": "/tmp/t", "recursive": true}), 302, false),
        (
            json!({"path": "/tmp/t", "recursive": true, "max_entries": 302}),
            302,
            false,
        ),
        (
            json!({"path": "/tmp/t", "recursive": true, "max_entries": 301}),
            301,
            true,
        ),
    ] {
        match guest.op("list", fields.clone()).await? {
            FileOpResponse::Listing { entries, truncated } => {
                assert_eq!((entries.len(), truncated.is_truncated()), (count, cut), "{fields}");
            }
            other => return Err(format!("{fields}: {other:?}").into()),
        }
    }
    // The proc file system has no sizes and entries that come and go.
    let proc = guest
        .op(
            "list",
            json!({"path": "/proc", "recursive": true, "max_entries": 20000}),
        )
        .await?;
    assert!(matches!(&proc, FileOpResponse::Listing { entries, .. } if entries.len() > 1000));
    assert!(
        matches!(guest.read("/proc/version").await?, ReadFileResponse::Content { data } if data.starts_with(b"Linux"))
    );
    Ok(())
}
