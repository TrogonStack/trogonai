/// The script a login shell runs to read the command off its own input.
///
/// The command never appears in the argv, so nothing between here and the shell has to quote it
/// and nothing that lists processes can read it. Standard input is redirected away before the
/// script runs, so a command that reads a line does not eat the rest of itself.
pub const SCRIPT_FROM_STDIN_LAUNCHER: &str = concat!(
    "script=$(command cat; command printf .)\n",
    "script=${script%.}\n",
    "eval \"$script\" </dev/null",
);
