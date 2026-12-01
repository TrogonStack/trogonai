use std::fs::File;
use std::path::PathBuf;
use std::process::Stdio;
use std::thread;

use futures_executor::block_on;
use futures_util::StreamExt as _;
use trogonai_harness_host::memory::{ScriptedReply, ScriptedTransport};

use trogon_std::env::{ReadEnv as _, SystemEnv};

use super::*;

struct GatedFile {
    file: File,
    gate: PathBuf,
    held: bool,
}

struct RecorderChild(std::process::Child);

impl Drop for RecorderChild {
    fn drop(&mut self) {
        if self.0.try_wait().is_ok_and(|status| status.is_none()) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

impl Write for GatedFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.file.write(bytes)?;
        if !self.held {
            self.held = true;
            std::fs::write(&self.gate, b"completed-sink-write")?;
            thread::sleep(Duration::from_secs(30));
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[test]
#[ignore = "worker for the abrupt recorder regression"]
fn recorder_abrupt_child_writes_one_complete_request_record() {
    let path = SystemEnv
        .var_os("TROGONAI_AGENT_HTTP_CAPTURE_REPAIR_PATH")
        .expect("the parent supplies the recorder path");
    let gate = SystemEnv
        .var_os("TROGONAI_AGENT_HTTP_CAPTURE_REPAIR_GATE")
        .expect("the parent supplies the recorder gate");
    let writer = GatedFile {
        file: File::create(path).expect("the real capture file can be created"),
        gate: gate.into(),
        held: false,
    };
    let recorder = HttpRecorder::with_writer(writer).expect("the recorder starts");
    let transport = RecordingHttpTransport::new(
        Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(200).body(b"ok"))),
        recorder,
    );
    let request = HttpRequest::post_json("https://provider.example/v1/chat", "{\"model\":\"repair-proof\"}");
    let mut response = block_on(transport.send(request)).expect("the public transport sends");
    let _ = block_on(response.body.next());
    thread::sleep(Duration::from_secs(30));
}

#[test]
fn abrupt_child_retains_strict_jsonl_and_the_expected_request() {
    let scratch = crate::scratch::TempTree::new("http-capture-abrupt-child");
    let path = scratch.path("capture.jsonl");
    let gate = scratch.path("sink-write-complete");
    let mut child = RecorderChild(
        std::process::Command::new(std::env::current_exe().expect("the test executable is available"))
            .args([
                "--ignored",
                "--exact",
                "http_capture::repair_tests::recorder_abrupt_child_writes_one_complete_request_record",
                "--nocapture",
            ])
            .env("TROGONAI_AGENT_HTTP_CAPTURE_REPAIR_PATH", &path)
            .env("TROGONAI_AGENT_HTTP_CAPTURE_REPAIR_GATE", &gate)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the recorder child starts"),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !gate.is_file() {
        assert!(
            Instant::now() < deadline,
            "the child never reached the sink-write boundary"
        );
        thread::sleep(Duration::from_millis(5));
    }
    child.0.kill().expect("the parent can abruptly terminate the child");
    let status = child.0.wait().expect("the child exit is observable");
    assert!(!status.success(), "the child must be terminated at the gate");

    let bytes = std::fs::read(&path).expect("the real capture file remains readable");
    assert!(!bytes.is_empty(), "the sink wrote before the child was terminated");
    assert!(bytes.ends_with(b"\n"), "a retained record must end at a JSONL boundary");
    let mut requests = 0;
    for line in bytes.split(|byte| *byte == b'\n').filter(|line| !line.is_empty()) {
        let record: schema::Record = serde_json::from_slice(line).expect("every retained JSONL line is complete");
        if let schema::Event::Request {
            method,
            path,
            body_present,
            payload,
            ..
        } = record.event
        {
            assert_eq!(method, "POST");
            assert_eq!(path, "https://provider.example/v1/chat");
            assert!(body_present);
            assert_eq!(
                payload.bytes().expect("the serialized payload is readable"),
                Bytes::from_static(b"{\"model\":\"repair-proof\"}")
            );
            requests += 1;
        }
    }
    assert_eq!(
        requests, 1,
        "the expected serialized request must be retained exactly once"
    );
}
