//! `trogonai-freehand PROMPT...`: runs one prompt as FreeHand in the current
//! directory, on the provider and model the person's profile already names.

use std::io::Write;
use std::process::ExitCode;

use trogonai_harness_cli::entry::{EntryDeps, Machine};

fn main() -> ExitCode {
    let mut err = std::io::stderr().lock();
    let prompt = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    if prompt.trim().is_empty() {
        let _ = writeln!(err, "usage: trogonai-freehand PROMPT...");
        return ExitCode::from(2);
    }
    let deps = match Machine::open().and_then(EntryDeps::open) {
        Ok(deps) => deps,
        Err(error) => {
            let _ = writeln!(err, "trogonai-freehand: {error}");
            return ExitCode::FAILURE;
        }
    };
    match trogonai_harness_freehand::run(&deps, &prompt) {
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
