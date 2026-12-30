//! Tokenize only the supported shell syntax. No expansion, redirection or subprocesses.
use super::*;

pub(super) fn compile(script: &str) -> Result<Vec<Step>, String> {
    if script.len() > MAX_COMMAND_BYTES || script.contains(['\n', '\r', '\0']) {
        return Err("expected a bounded single-line command".into());
    }
    let mut chars = script.chars().peekable();
    let mut steps = Vec::new();
    let mut connector = Connector::Always;
    let mut args = Vec::new();
    let mut word = None::<String>;
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | ';' | '|' | '&' => {
                if let Some(term) = word.take() {
                    args.push(term);
                }
                if matches!(c, ' ' | '\t') {
                    continue;
                }
                let step = parse(&args, connector)?;
                connector = match c {
                    ';' => Connector::Always,
                    '&' if chars.next_if_eq(&'&').is_some() => Connector::OnSuccess,
                    '|' if chars.next_if_eq(&'|').is_some() => Connector::OnFailure,
                    '|' if !matches!(step.action, Operation::Substitute(_)) => Connector::Pipe,
                    _ => return Err("unsupported command operator".into()),
                };
                steps.push(step);
                if steps.len() > MAX_STEPS {
                    return Err("too many commands".into());
                }
                args.clear();
            }
            '\'' | '"' => {
                let term = word.get_or_insert_with(String::new);
                loop {
                    let ch = chars.next().ok_or("unterminated quoted word")?;
                    if ch == c {
                        break;
                    }
                    match ch {
                        '$' | '`' if c == '"' => return Err("expansion is unsupported".into()),
                        '\\' if c == '"' => {
                            let escaped = chars.next().ok_or("unfinished escape")?;
                            if !matches!(escaped, '$' | '`' | '"' | '\\') {
                                term.push('\\');
                            }
                            term.push(escaped);
                        }
                        _ => term.push(ch),
                    }
                }
            }
            '\\' => word
                .get_or_insert_with(String::new)
                .push(chars.next().ok_or("unfinished escape")?),
            '$' | '`' | '(' | ')' | '<' | '>' | '*' | '?' | '[' | ']' | '{' | '}' | '~' | '#'
            | '!' => {
                return Err("unsupported shell syntax".into());
            }
            _ => word.get_or_insert_with(String::new).push(c),
        }
    }
    if let Some(term) = word {
        args.push(term);
    }
    if !args.is_empty() || steps.is_empty() || !matches!(connector, Connector::Always) {
        steps.push(parse(&args, connector)?);
    }
    if steps.len() > MAX_STEPS {
        return Err("too many commands".into());
    }
    Ok(steps)
}

fn parse(args: &[String], connector: Connector) -> Result<Step, String> {
    let piped = matches!(connector, Connector::Pipe);
    let terms = args.iter().map(String::as_str).collect::<Vec<_>>();
    let (action, file) = match terms.as_slice() {
        ["true"] if !piped => (Operation::Succeed, None),
        ["false"] if !piped => (Operation::Fail, None),
        ["echo", words @ ..] if !piped && !words.first().is_some_and(|s| s.starts_with('-')) => {
            (Operation::Echo(words.join(" ")), None)
        }
        ["sed", "-i", expression, file] if !piped => (
            Operation::Substitute(substitutions(expression)?),
            Some(*file),
        ),
        _ => {
            let (args, file) = if piped {
                (terms.as_slice(), None)
            } else {
                let (file, args) = terms.split_last().ok_or("expected command")?;
                (args, Some(*file))
            };
            let operation = match args {
                ["cat"] => Operation::Cat,
                ["grep", "-Fx", pattern] if valid_pattern(pattern) => {
                    Operation::ExactLine((*pattern).to_owned())
                }
                ["grep", "-F", pattern] if valid_pattern(pattern) => {
                    Operation::FixedString((*pattern).to_owned())
                }
                ["head", "-n", n] => Operation::Head(count(n)?),
                ["tail", "-n", n] => Operation::Tail(count(n)?),
                ["wc", "-c"] => Operation::CountBytes,
                ["wc", "-l"] => Operation::CountLines,
                _ => return Err("unsupported command in trial shell".into()),
            };
            (operation, file)
        }
    };
    if let Some(name) = file
        && (matches!(name, "" | "." | "..")
            || name.starts_with('-')
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
    {
        return Err("expected a workspace file name".into());
    }
    Ok(Step {
        action,
        connector,
        file: file.map(str::to_owned),
    })
}

fn count(n: &str) -> Result<u32, String> {
    n.parse::<u32>()
        .ok()
        .filter(|value| !n.starts_with('+') && *value <= MAX_BYTES as u32)
        .ok_or_else(|| "unsupported line count".into())
}

fn substitutions(script: &str) -> Result<Vec<Substitution>, String> {
    let mut changes = Vec::new();
    for rule in script.split(';') {
        let fields = rule.split('/').collect::<Vec<_>>();
        match fields.as_slice() {
            ["s", source, replacement, ""] if literal(source) && literal(replacement) => {
                changes.push(Substitution {
                    source: source.to_string(),
                    replacement: replacement.to_string(),
                });
            }
            _ => return Err("unsupported sed substitution".into()),
        }
        if changes.len() > MAX_STEPS {
            return Err("too many substitutions".into());
        }
    }
    Ok(changes)
}
