use std::{env, fs, process::ExitCode};

use durable_nats_wasm_worker::{Capture, CaptureError, Report};
use serde_json::json;

#[path = "wasm-replay/keys.rs"]
mod keys;

const USAGE: &str = "usage: wasm-replay CAPTURE ORIGINAL [--patch MODULE | --protected-key-file FILE --origin ORIGIN] [--json]";

enum Output {
    Clear(Box<Report>),
    Protected(&'static str, bool),
}

async fn run(args: &[String]) -> Result<Output, &'static str> {
    if let [capture, original, flag, file, scope, origin] = args {
        if flag != "--protected-key-file" || scope != "--origin" {
            return Err(USAGE);
        }
        let codec = keys::load(file, origin).ok_or("protected_key_unavailable")?;
        let bytes = fs::read(capture).map_err(|_| "capture_unreadable")?;
        let guest = fs::read(original).map_err(|_| "original_unreadable")?;
        let (label, reproduced) = Capture::replay_protected(&bytes, &guest, &codec)
            .await
            .map_err(|_| "protected_capture_refused")?;
        return Ok(Output::Protected(label, reproduced));
    }
    let (files, patch) = match args {
        [_, _] => (args, None),
        [_, _, flag, path] if flag == "--patch" => (&args[..2], Some(path)),
        _ => return Err(USAGE),
    };
    let data = fs::read(&files[0]).map_err(|_| "capture_unreadable")?;
    let capture = Capture::parse(&data).map_err(|error| match error {
        CaptureError::InsufficientHistory => "insufficient_history",
        CaptureError::Protected => "protected_capture",
        CaptureError::UnsupportedVersion => "unsupported_version",
        CaptureError::Corrupt => "corrupt",
    })?;
    let original = fs::read(&files[1]).map_err(|_| "original_unreadable")?;
    let patch = patch
        .map(fs::read)
        .transpose()
        .map_err(|_| "patch_unreadable")?;
    Ok(Output::Clear(Box::new(
        capture.replay(&original, patch.as_deref()).await,
    )))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let mut args: Vec<_> = env::args().skip(1).collect();
    if matches!(args.as_slice(), [flag] if flag == "--help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let json = args.last().is_some_and(|arg| arg == "--json");
    if json {
        args.pop();
    }
    match run(&args).await {
        Ok(Output::Protected(label, reproduced)) => {
            if json {
                println!(
                    "{}",
                    json!({"protected":true,"original":{"outcome":{"type":label}}})
                );
            } else {
                println!("protected: {label}");
            }
            if reproduced {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Ok(Output::Clear(report)) => {
            if json {
                println!("{}", json!(report));
            } else {
                print!("{report}");
            }
            if report.original.outcome.reproduced()
                && report
                    .patch
                    .is_none_or(|patch| patch.outcome == report.original.outcome)
            {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(error) => {
            if json {
                println!("{}", json!({"error": error}));
            } else {
                eprintln!("{error}");
            }
            ExitCode::from(2)
        }
    }
}
