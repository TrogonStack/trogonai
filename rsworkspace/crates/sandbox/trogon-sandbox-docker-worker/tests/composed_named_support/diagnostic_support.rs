//! Bounded, redacted tails of the output of the processes the lane owns.

use super::*;

pub(super) const DIAGNOSTIC_BYTES: usize = 8192;

pub(super) fn redact(line: &[u8], secrets: &[String]) -> String {
    let mut text = String::from_utf8_lossy(line).into_owned();
    for secret in secrets.iter().filter(|secret| !secret.is_empty()) {
        text = text.replace(secret, "[redacted]");
    }
    let mut diagnostic = text
        .split_whitespace()
        .map(|word| {
            if word.len() >= 32 && word.bytes().filter(|byte| byte.is_ascii_alphanumeric()).count() >= 24 {
                "[redacted long diagnostic token]"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    if diagnostic.len() > DIAGNOSTIC_BYTES {
        let mut start = diagnostic.len() - DIAGNOSTIC_BYTES;
        while !diagnostic.is_char_boundary(start) {
            start += 1;
        }
        diagnostic.drain(..start);
    }
    diagnostic
}

fn append_tail(tail: &Arc<Mutex<String>>, line: String) {
    let mut tail = locked(tail);
    tail.push_str(&line);
    tail.push('\n');
    while tail.len() > DIAGNOSTIC_BYTES {
        let end = tail.find('\n').map_or(tail.len(), |index| index + 1);
        tail.drain(..end);
    }
}

pub(super) async fn drain_tail<R: AsyncRead + Unpin>(mut reader: R, tail: Arc<Mutex<String>>, secrets: Vec<String>) {
    let mut buffer = [0; 2048];
    let mut line = Vec::new();
    let mut discarded = false;
    while let Ok(count) = reader.read(&mut buffer).await {
        if count == 0 {
            break;
        }
        for byte in &buffer[..count] {
            if *byte == b'\n' {
                append_tail(
                    &tail,
                    if discarded {
                        "[oversized diagnostic line omitted]".into()
                    } else {
                        redact(&line, &secrets)
                    },
                );
                line.clear();
                discarded = false;
            } else if !discarded {
                if line.len() == DIAGNOSTIC_BYTES {
                    line.clear();
                    discarded = true;
                } else {
                    line.push(*byte);
                }
            }
        }
    }
    if discarded {
        append_tail(&tail, "[oversized diagnostic line omitted]".into());
    } else if !line.is_empty() {
        append_tail(&tail, redact(&line, &secrets));
    }
}
