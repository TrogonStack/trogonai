//! `trogonai-freehand PROMPT...`: runs one prompt as FreeHand in the current
//! directory, on the provider and model the person's profile already names.

use std::io::Write;
use std::process::ExitCode;

use trogonai_harness_cli::entry::{EntryDeps, Machine};
use trogonai_harness_freehand::{STYLE_NAME, launch, open, reopen};
use trogonai_harness_style::PromptCommand;

fn main() -> ExitCode {
    if std::env::args_os().skip(1).eq(["--licenses"]) {
        let texts = concat!(
            include_str!("../../../../../LICENSES/Apache-2.0.txt"),
            "\n",
            include_str!("../../../../../LICENSES/MIT.txt"),
        );
        return match std::io::stdout().lock().write_all(texts.as_bytes()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    let mut err = std::io::stderr().lock();
    let Some(command) = PromptCommand::parse(std::env::args().skip(1)) else {
        let _ = writeln!(
            err,
            "usage: trogonai-freehand [--print-session-id] [--resume ID] [--] PROMPT... | --licenses"
        );
        return ExitCode::from(2);
    };
    let deps = match Machine::open().and_then(EntryDeps::open) {
        Ok(deps) => deps,
        Err(error) => {
            let _ = writeln!(err, "trogonai-freehand: {error}");
            return ExitCode::FAILURE;
        }
    };
    let launch = match launch(&deps) {
        Ok(launch) => launch,
        Err(error) => {
            let _ = writeln!(err, "trogonai-freehand: {error}");
            return ExitCode::FAILURE;
        }
    };
    let workspace = launch.workspace.clone();
    match command.run(&deps.profile.store, STYLE_NAME, &workspace, &mut err, |id| match id {
        Some(id) => reopen(&deps, launch, id),
        None => open(&deps, launch),
    }) {
        Ok(reply) => {
            for notice in &reply.notices {
                let _ = writeln!(err, "{}", notice.trim_end());
            }
            // The answer is the run's whole output, so failing to write it
            // fails the run.
            match writeln!(std::io::stdout().lock(), "{}", reply.answer) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            }
        }
        Err(error) => {
            let _ = writeln!(err, "trogonai-freehand: {error}");
            ExitCode::FAILURE
        }
    }
}
