use std::fmt::Write as _;

use trogon_sandbox_wasmkernel_protocol::RunRequest;

use crate::constants::MAX_COMMAND_BYTES;
use crate::request_error::RequestError;

/// The shell text that runs the request's command with its variables. wasmkernel takes a script and no argument list.
///
/// Every value stands in single quotes, where the shell gives no character a meaning but the closing quote. `exec`
/// makes the program replace the shell, so its exit and signals are the command's own, and `--` keeps the program
/// from being read as an option of `exec`.
pub(crate) fn run_script(request: &RunRequest) -> Result<String, RequestError> {
    // wasmkernel writes the shell's variables to a file in the guest when it exits, which a program that `exec` cannot
    // find would leave it to do.
    let mut script = String::from("trap - EXIT\n");
    for (name, value) in request.env.iter() {
        // Exported here and not through wasmkernel's `env`, whose wrapper keeps its own state in `__wcs_*` variables
        // that a caller's variable of the same name would replace.
        let _ = write!(script, "export {name}=");
        quote(value, &mut script);
        script.push('\n');
    }
    script.push_str("exec --");
    for arg in request.command.argv() {
        script.push(' ');
        quote(arg, &mut script);
    }
    let cwd = request.cwd.as_ref().map_or(0, |cwd| cwd.as_operand().len());
    if script.len() + cwd > MAX_COMMAND_BYTES {
        return Err(RequestError::CommandTooLong);
    }
    Ok(script)
}

fn quote(value: &str, script: &mut String) {
    script.push('\'');
    script.push_str(&value.replace('\'', r"'\''"));
    script.push('\'');
}

#[cfg(test)]
mod tests;
