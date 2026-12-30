//! A bounded subset of shell expressions and text utilities with no I/O imports.

wit_bindgen::generate!({ path: "../wit", world: "commands" });

use exports::trogon::trial::utility::{Connector, Guest, Operation, Outcome, Step, Substitution};

mod parse;

const MAX_BYTES: usize = 256 * 1024;
const MAX_COMMAND_BYTES: usize = 4096;
const MAX_STEPS: usize = 8;

struct Commands;
export!(Commands);

impl Guest for Commands {
    fn compile(script: String) -> Result<Vec<Step>, String> {
        parse::compile(&script)
    }

    fn execute(action: Operation, contents: String) -> Result<Outcome, String> {
        if contents.len() > MAX_BYTES {
            return Err("file exceeds shell limit".into());
        }
        let mut output = Outcome {
            exit_code: 0,
            stdout: String::new(),
            proposed_write: None,
        };
        match action {
            Operation::Cat => output.stdout = contents,
            Operation::ExactLine(pattern) => grep(&mut output, &contents, &pattern, true)?,
            Operation::FixedString(pattern) => grep(&mut output, &contents, &pattern, false)?,
            Operation::Head(n) => {
                output.stdout = contents.split_inclusive('\n').take(n as usize).collect();
            }
            Operation::Tail(n) => {
                let lines = contents.split_inclusive('\n');
                let skip = lines.clone().count().saturating_sub(n as usize);
                output.stdout = lines.skip(skip).collect();
            }
            Operation::CountLines => {
                let lines = contents.bytes().filter(|b| *b == b'\n').count();
                output.stdout = format!("{lines}\n");
            }
            Operation::CountBytes => output.stdout = format!("{}\n", contents.len()),
            Operation::Echo(text) => {
                if text.len() > MAX_COMMAND_BYTES {
                    return Err("echo argument exceeds shell limit".into());
                }
                output.stdout = format!("{text}\n");
            }
            Operation::Succeed => {}
            Operation::Fail => output.exit_code = 1,
            Operation::Substitute(changes) => {
                if changes.is_empty()
                    || changes.len() > MAX_STEPS
                    || changes
                        .iter()
                        .any(|rule| !literal(&rule.source) || !literal(&rule.replacement))
                {
                    return Err("unsupported sed substitutions".into());
                }
                let mut edited = String::new();
                for line in contents.split_inclusive('\n') {
                    let mut line = line.to_owned();
                    for rule in &changes {
                        line = line.replacen(&rule.source, &rule.replacement, 1);
                    }
                    if edited.len() + line.len() > MAX_BYTES {
                        return Err("edited file exceeds shell limit".into());
                    }
                    edited.push_str(&line);
                }
                output.proposed_write = Some(edited);
            }
        }
        Ok(output)
    }
}

fn literal(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_COMMAND_BYTES
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_=-".contains(&b))
}

fn grep(output: &mut Outcome, contents: &str, pattern: &str, exact: bool) -> Result<(), String> {
    if !valid_pattern(pattern) {
        return Err("unsupported grep pattern".into());
    }
    for line in contents.split_terminator('\n') {
        if if exact {
            line == pattern
        } else {
            line.contains(pattern)
        } {
            if output.stdout.len() + line.len() + 1 > MAX_BYTES {
                return Err("grep output exceeds shell limit".into());
            }
            output.stdout.push_str(line);
            output.stdout.push('\n');
        }
    }
    output.exit_code = i32::from(output.stdout.is_empty());
    Ok(())
}

fn valid_pattern(text: &str) -> bool {
    text.len() <= MAX_COMMAND_BYTES && !text.starts_with('-') && !text.contains(['\n', '\r', '\0'])
}

#[cfg(test)]
mod tests;
