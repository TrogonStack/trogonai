//! Unit tests for the `replay` module.

use super::*;
use trogonai_harness_host::memory::MemoryFileSystem;

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn build_tape(cols: u16, rows: u16, version: &str, frames: &[(i32, Kind, &[u8])]) -> Vec<u8> {
    let mut bytes = TapeHeader::new(cols, rows, 123_456_789, version).encode();
    for (delta_ms, kind, payload) in frames {
        bytes.extend(
            Frame {
                delta_ms: *delta_ms,
                kind: *kind,
                payload,
            }
            .encode(),
        );
    }
    bytes
}

async fn run_captured(args: &[String], files: &dyn FileSystem) -> (u8, CaptureOutput) {
    let tracer = Tracer::disabled();
    let mut capture = CaptureOutput::default();
    let exit_code = run_with_output(args, files, &tracer, &mut capture)
        .await
        .expect("a reachable tape never defeats the terminal engine");
    (exit_code, capture)
}

#[test]
fn parse_args_requires_a_positional_tape_path() {
    assert_eq!(parse_args(&args(&[])).unwrap_err(), ArgsError::MissingTapePath);
    assert_eq!(
        parse_args(&args(&["--frames", "--json"])).unwrap_err(),
        ArgsError::MissingTapePath
    );
    let raw = args(&["tape.trogonaitape"]);
    let opts = parse_args(&raw).expect("one positional path parses");
    assert_eq!(opts.path, "tape.trogonaitape");
    assert!(!opts.frames);
}

#[test]
fn parse_args_accepts_supported_flags() {
    let raw = args(&[
        "--frames",
        "t.trogonaitape",
        "--json",
        "--golden",
        "out.txt",
        "--frames-dir",
        "frames-out",
    ]);
    let opts = parse_args(&raw).expect("every supported flag parses");
    assert_eq!(opts.path, "t.trogonaitape");
    assert!(opts.frames);
    assert!(opts.json);
    assert_eq!(opts.golden_path, Some("out.txt"));
    assert_eq!(opts.frames_dir, Some("frames-out"));
}

#[test]
fn parse_args_rejects_invalid_forms() {
    assert_eq!(
        parse_args(&args(&["a.trogonaitape", "b.trogonaitape"])).unwrap_err(),
        ArgsError::TooManyArgs
    );
    assert_eq!(
        parse_args(&args(&["a.trogonaitape", "--unknown"])).unwrap_err(),
        ArgsError::UnknownFlag
    );
    assert_eq!(
        parse_args(&args(&["a.trogonaitape", "--golden"])).unwrap_err(),
        ArgsError::MissingGoldenPath
    );
    assert_eq!(
        parse_args(&args(&["a.trogonaitape", "--frames-dir"])).unwrap_err(),
        ArgsError::MissingFramesDirPath
    );
}

#[test]
fn minimal_stdout_tape_replays_to_final_grid_snapshot() {
    let tape = build_tape(5, 2, "vtest", &[(0, Kind::Stdout, b"hi")]);
    let files = MemoryFileSystem::new().with_bytes("/stdout.trogonaitape", tape);

    let (exit_code, capture) = futures_executor::block_on(run_captured(&args(&["/stdout.trogonaitape"]), &files));
    assert_eq!(exit_code, 0);
    assert_eq!(capture.stdout, "|hi   |\n|     |\n");
    assert_eq!(capture.stderr, "");
}

#[test]
fn frames_mode_prints_non_marker_frame_snapshots_only() {
    let tape = build_tape(
        4,
        1,
        "vtest",
        &[(3, Kind::Marker, b"ignored"), (7, Kind::Stdout, b"ok")],
    );
    let files = MemoryFileSystem::new().with_bytes("/frames.trogonaitape", tape);

    let (exit_code, capture) =
        futures_executor::block_on(run_captured(&args(&["/frames.trogonaitape", "--frames"]), &files));
    assert_eq!(exit_code, 0);
    assert!(capture.stdout.contains("\n--- frame 2 (stdout, +7ms) ---\n"));
    assert!(!capture.stdout.contains("marker"));
    assert!(capture.stdout.contains("|ok  |\n"));
}

#[test]
fn json_summary_reports_frame_resize_and_stdout_metadata() {
    let resize = [2u16.to_le_bytes(), 2u16.to_le_bytes()].concat();
    let tape = build_tape(
        4,
        1,
        "vtest",
        &[(1, Kind::Stdout, b"ab"), (2, Kind::Resize, resize.as_slice())],
    );
    let files = MemoryFileSystem::new().with_bytes("/summary.trogonaitape", tape);

    let (exit_code, capture) =
        futures_executor::block_on(run_captured(&args(&["/summary.trogonaitape", "--json"]), &files));
    assert_eq!(exit_code, 0);
    assert!(capture.stdout.contains("\"frame_count\":2"));
    assert!(capture.stdout.contains("\"resize_count\":1"));
    assert!(capture.stdout.contains("\"stdout_bytes\":2"));
}

#[test]
fn json_output_escapes_metadata_strings() {
    let version = "v\"\\\n\t\u{1}";
    let tape = build_tape(3, 1, version, &[(0, Kind::Stdout, b"x")]);
    let files = MemoryFileSystem::new().with_bytes("/escape.trogonaitape", tape);

    let (exit_code, capture) =
        futures_executor::block_on(run_captured(&args(&["/escape.trogonaitape", "--json"]), &files));
    assert_eq!(exit_code, 0);
    let parsed: serde_json::Value =
        serde_json::from_str(capture.stdout.trim()).expect("an escaped message is still one document");
    assert_eq!(parsed["version"], version);
}

#[test]
fn json_output_includes_unknown_frame_metadata_without_altering_grid() {
    let tape = build_tape(3, 1, "vtest", &[(5, Kind::from_byte(200), b"ignored")]);
    let files = MemoryFileSystem::new().with_bytes("/unknown-json.trogonaitape", tape);

    let (exit_code, capture) =
        futures_executor::block_on(run_captured(&args(&["/unknown-json.trogonaitape", "--json"]), &files));
    assert_eq!(exit_code, 0);
    assert_eq!(
        capture.stdout,
        "{\"cols\":3,\"rows\":1,\"epoch_ms\":123456789,\"version\":\"vtest\",\"frames\":[{\"delta_ms\":5,\"kind\":\"unknown\",\"len\":7}],\"frame_count\":1,\"resize_count\":0,\"stdout_bytes\":0}\n"
    );
}

#[test]
fn json_replay_recovers_an_incomplete_final_frame_through_stderr() {
    let mut tape = build_tape(4, 1, "vtest", &[(0, Kind::Stdout, b"ok")]);
    tape.extend_from_slice(&[1, 2, 3]);
    let files = MemoryFileSystem::new().with_bytes("/truncated-tail.trogonaitape", tape);

    let (exit_code, capture) =
        futures_executor::block_on(run_captured(&args(&["/truncated-tail.trogonaitape", "--json"]), &files));
    assert_eq!(exit_code, 0);
    let parsed: serde_json::Value =
        serde_json::from_str(capture.stdout.trim()).expect("the summary is still one document");
    assert_eq!(parsed["frame_count"], 1);
    assert_eq!(
        capture.stderr,
        "trogonai-agent replay: ignored incomplete final tape frame\n"
    );
}

#[test]
fn frames_mode_prints_unknown_frame_snapshots_without_trapping() {
    let tape = build_tape(3, 1, "vtest", &[(8, Kind::from_byte(201), b"ignored")]);
    let files = MemoryFileSystem::new().with_bytes("/unknown-frames.trogonaitape", tape);

    let (exit_code, capture) = futures_executor::block_on(run_captured(
        &args(&["/unknown-frames.trogonaitape", "--frames"]),
        &files,
    ));
    assert_eq!(exit_code, 0);
    assert_eq!(capture.stdout, "\n--- frame 1 (unknown, +8ms) ---\n|   |\n");
}

#[test]
fn golden_path_writes_final_snapshot_and_suppresses_final_stdout() {
    let tape = build_tape(4, 1, "vtest", &[(0, Kind::Stdout, b"ok")]);
    let files = MemoryFileSystem::new().with_bytes("/golden.trogonaitape", tape);

    let (exit_code, capture) = futures_executor::block_on(run_captured(
        &args(&["/golden.trogonaitape", "--golden", "/golden.txt"]),
        &files,
    ));
    assert_eq!(exit_code, 0);
    assert_eq!(capture.stdout, "");
    assert_eq!(
        files.snapshot("/golden.txt").expect("the golden file was written"),
        "|ok  |\n"
    );
}

#[test]
fn frames_dir_writes_manifest_and_per_frame_grid_artifacts() {
    let resize = [6u16.to_le_bytes(), 2u16.to_le_bytes()].concat();
    let tape = build_tape(
        5,
        2,
        "vtest",
        &[
            (1, Kind::Stdout, b"hello"),
            (2, Kind::Marker, b"hello"),
            (3, Kind::Resize, resize.as_slice()),
        ],
    );
    let files = MemoryFileSystem::new().with_bytes("/frames-dir.trogonaitape", tape);

    let (exit_code, _capture) = futures_executor::block_on(run_captured(
        &args(&["/frames-dir.trogonaitape", "--frames-dir", "/frames-dir-out"]),
        &files,
    ));
    assert_eq!(exit_code, 0);

    let manifest = files
        .snapshot("/frames-dir-out/manifest.json")
        .expect("the manifest was written");
    assert!(manifest.contains("\"frame_count\":3"));
    assert!(manifest.contains("\"resize_count\":1"));
    assert!(manifest.contains("\"stdout_bytes\":5"));

    let frame_json = files
        .snapshot("/frames-dir-out/frames/0001.json")
        .expect("the first frame's json was written");
    assert!(frame_json.contains("\"index\":1"));
    assert!(frame_json.contains("\"kind\":\"stdout\""));
    assert!(frame_json.contains("\"cursor\""));
    assert!(frame_json.contains("\"footer_candidates\""));
    assert!(frame_json.contains("\"visible_markers\""));

    let frame_grid = files
        .snapshot("/frames-dir-out/frames/0001.grid.txt")
        .expect("the first frame's grid was written");
    assert_eq!(frame_grid, "|hello|\n|     |\n");
}

#[test]
fn run_missing_tape_path_returns_current_stderr() {
    let files = MemoryFileSystem::new();
    let (exit_code, capture) = futures_executor::block_on(run_captured(&args(&[]), &files));
    assert_eq!(exit_code, 1);
    assert!(capture.stderr.starts_with("trogonai-agent replay: missing tape path\n"));
}

#[test]
fn json_failures_use_stdout_for_missing_arguments_files_and_malformed_tapes() {
    let files = MemoryFileSystem::new();

    let (exit_code, missing_arg) = futures_executor::block_on(run_captured(&args(&["--json"]), &files));
    assert_eq!(exit_code, 1);
    assert_eq!(missing_arg.stderr.len(), 0);
    assert!(missing_arg.stdout.contains("\"code\":\"MissingTapePath\""));

    let (exit_code, missing_file) = futures_executor::block_on(run_captured(
        &args(&["/definitely/missing/trogonai-replay.trogonaitape", "--json"]),
        &files,
    ));
    assert_eq!(exit_code, 1);
    assert_eq!(missing_file.stderr.len(), 0);
    let parsed: serde_json::Value =
        serde_json::from_str(missing_file.stdout.trim()).expect("a missing tape is still one document");
    assert_eq!(parsed["kind"], "replay");
    assert_eq!(parsed["code"], "FileNotFound");

    let files = files.with_bytes("/bad-json.trogonaitape", b"not a tape".to_vec());
    let (exit_code, malformed) =
        futures_executor::block_on(run_captured(&args(&["/bad-json.trogonaitape", "--json"]), &files));
    assert_eq!(exit_code, 1);
    assert_eq!(malformed.stderr.len(), 0);
    let parsed: serde_json::Value =
        serde_json::from_str(malformed.stdout.trim()).expect("a malformed tape is still one document");
    assert_eq!(parsed["kind"], "replay");
}

#[test]
fn run_malformed_tape_returns_bad_tape_stderr() {
    let files = MemoryFileSystem::new().with_bytes("/malformed.trogonaitape", b"not a tape".to_vec());
    let (exit_code, capture) = futures_executor::block_on(run_captured(&args(&["/malformed.trogonaitape"]), &files));
    assert_eq!(exit_code, 1);
    assert!(capture.stderr.starts_with("trogonai-agent replay: bad tape"));
}
