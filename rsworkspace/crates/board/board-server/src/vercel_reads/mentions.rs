use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

use board_domain::{
    board::Principal,
    thread::{Content, Message},
};
use board_runtime::{access::Caller, thread_history::ThreadHistory};
use serde::Serialize;
use serde_json::Value;

use super::{
    ReadError, Reads, author_parts,
    identity::{actor_directory, bound_actor_ref, configured_actor, wire_user_id},
    scope::Scope,
};

pub(super) use crate::vercel_reads::constants::MENTIONS_MAX_MESSAGE_TEXT_UTF16 as MAX_MESSAGE_TEXT_UTF16;

#[derive(Clone, Serialize)]
struct MentionActor {
    id: String,
    handle: String,
    name: String,
}

#[derive(Serialize)]
struct Mention {
    written: String,
    actor: Option<MentionActor>,
    candidates: Vec<MentionActor>,
}

#[derive(Default)]
pub(super) struct SettledMentions(Vec<Mention>);

impl SettledMentions {
    pub(super) fn add_to(self, response: &mut Value, kept: &str) -> Result<(), ReadError> {
        if self.0.is_empty() {
            return Ok(());
        }
        let recorded: BTreeSet<_> = tokens(kept)
            .into_iter()
            .filter_map(|token| token.exact.then_some(token.name))
            .collect();
        let mut mentions = self.0;
        for mention in &mut mentions {
            if mention
                .actor
                .as_ref()
                .is_some_and(|actor| !recorded.contains(actor.id.as_str()))
                && let Some(actor) = mention.actor.take()
            {
                mention.candidates.push(actor);
            }
        }
        response["mentions"] = super::wire::encode(mentions)?;
        Ok(())
    }
}

pub(super) async fn settle(
    reads: &Reads,
    caller: &Caller,
    scope: Option<&Scope>,
    content: &mut Content,
    thread: Option<&ThreadHistory>,
) -> Result<SettledMentions, ReadError> {
    let text = &content.markdown;
    let handles: Vec<_> = tokens(text).into_iter().filter(|token| !token.exact).collect();
    if handles.is_empty() {
        return Ok(SettledMentions::default());
    }
    let actors: Vec<_> = Box::pin(actor_directory(reads, caller, scope))
        .await?
        .into_values()
        .filter_map(|view| {
            let (id, handle, name) = (view["id"].as_str()?, view["handle"].as_str()?, view["name"].as_str()?);
            if id.contains(']') || id.chars().any(char::is_whitespace) {
                return None;
            }
            Some(MentionActor {
                id: id.to_owned(),
                handle: handle.to_owned(),
                name: name.to_owned(),
            })
        })
        .collect();
    let mut seen = BTreeMap::new();
    let mut mentions = Vec::new();
    let mut rewritten = String::with_capacity(text.len());
    let mut from = 0;
    for token in handles {
        let key = token.name.to_ascii_lowercase();
        let written = &text[token.span.clone()];
        let index = *seen.entry(key).or_insert_with(|| {
            let index = mentions.len();
            mentions.push(resolve(reads, written, token.name, &actors, thread));
            index
        });
        rewritten.push_str(&text[from..token.span.start]);
        if let Some(actor) = &mentions[index].actor {
            rewritten.push_str("@[");
            rewritten.push_str(&actor.id);
            rewritten.push(']');
        } else {
            rewritten.push_str(written);
        }
        from = token.span.end;
    }
    rewritten.push_str(&text[from..]);
    if rewritten.encode_utf16().count() <= MAX_MESSAGE_TEXT_UTF16 {
        content.markdown = rewritten;
    } else {
        for mention in &mut mentions {
            if let Some(actor) = mention.actor.take() {
                mention.candidates.push(actor);
            }
        }
    }
    Ok(SettledMentions(mentions))
}

fn resolve(
    reads: &Reads,
    written: &str,
    handle: &str,
    actors: &[MentionActor],
    thread: Option<&ThreadHistory>,
) -> Mention {
    let full: Vec<_> = actors
        .iter()
        .filter(|actor| actor.handle.eq_ignore_ascii_case(handle))
        .collect();
    let actor = match full.as_slice() {
        [only] => Some(*only),
        _ => thread.and_then(|thread| {
            let mut wrote = full.iter().copied().filter(|actor| {
                thread.state.messages().any(|message| {
                    let metadata = thread.messages.get(&message.id);
                    bound_actor_ref(
                        reads,
                        &message.author,
                        metadata.and_then(|metadata| metadata.author_is_workload),
                        metadata.and_then(|metadata| metadata.author_profile.as_ref()),
                    ) == actor.id
                })
            });
            let only = wrote.next()?;
            wrote.next().is_none().then_some(only)
        }),
    };
    let candidates = if actor.is_some() {
        Vec::new()
    } else if full.is_empty() && !handle.contains('/') {
        actors
            .iter()
            .filter(|actor| {
                actor
                    .handle
                    .split_once('/')
                    .is_some_and(|(_, name)| name.eq_ignore_ascii_case(handle))
            })
            .cloned()
            .collect()
    } else {
        full.into_iter().cloned().collect()
    };
    Mention {
        written: written.into(),
        actor: actor.cloned(),
        candidates,
    }
}

pub(super) fn imported_text<'a>(reads: &Reads, message: &'a Message, workload: Option<bool>) -> Cow<'a, str> {
    let text = message
        .content
        .as_option()
        .map_or("", |content| content.markdown.as_str());
    if workload != Some(true) {
        return Cow::Borrowed(text);
    }
    let mentioned: BTreeMap<_, _> = message
        .mentioned_profiles()
        .into_iter()
        .map(|(id, actor)| (id.as_str(), actor))
        .collect();
    if mentioned.is_empty() {
        return Cow::Borrowed(text);
    }
    let mut rewritten = String::new();
    let mut from = 0;
    for token in tokens(text).into_iter().filter(|token| token.exact) {
        if text[..token.span.start].ends_with('\\') {
            continue;
        }
        let Some(actor) = mentioned.get(token.name) else {
            continue;
        };
        let reference = bound_actor_ref(reads, token.name, workload, Some(actor.profile()));
        if reference == token.name {
            continue;
        }
        rewritten.push_str(&text[from..token.span.start]);
        rewritten.push_str("@[");
        rewritten.push_str(&reference);
        rewritten.push(']');
        from = token.span.end;
    }
    if from == 0 {
        Cow::Borrowed(text)
    } else {
        rewritten.push_str(&text[from..]);
        Cow::Owned(rewritten)
    }
}

pub(super) fn matches(reads: &Reads, text: &str, wanted: &str, caller: &Caller) -> bool {
    let name = wanted.trim_start_matches('@');
    if wanted == "me" {
        let own = caller.actor();
        let details = caller.actor_profile();
        let workload = Some(matches!(caller.access.principal, Principal::Workload(_)));
        let reference = bound_actor_ref(reads, &own, workload, details.as_ref());
        let projected_handle = configured_actor(reads, &own, workload, details.as_ref())
            .and_then(|(_, view)| view["handle"].as_str().map(str::to_owned));
        let (principal, profile) = author_parts(&own);
        let handle = details
            .as_ref()
            .and_then(|details| details.workflow_repository.as_deref())
            .unwrap_or_else(|| wire_user_id(&principal));
        let handle = profile.map_or_else(|| handle.to_owned(), |profile| format!("{handle}/{profile}"));
        return tokens(text).into_iter().any(|token| {
            if token.exact {
                token.name == own || token.name == reference
            } else {
                token.name.eq_ignore_ascii_case(&handle)
                    || projected_handle
                        .as_ref()
                        .is_some_and(|handle| token.name.eq_ignore_ascii_case(handle))
            }
        });
    }
    tokens(text).into_iter().any(|token| {
        if token.exact {
            let (principal, profile) = author_parts(token.name);
            let handle = wire_user_id(&principal);
            token.name == name
                || principal.eq_ignore_ascii_case(name)
                || handle.eq_ignore_ascii_case(name)
                || profile.is_some_and(|profile| {
                    format!("{principal}/{profile}").eq_ignore_ascii_case(name)
                        || format!("{handle}/{profile}").eq_ignore_ascii_case(name)
                })
        } else {
            token.name.eq_ignore_ascii_case(name)
                || token
                    .name
                    .split_once('/')
                    .is_some_and(|(principal, _)| principal.eq_ignore_ascii_case(name))
        }
    })
}

struct Token<'a> {
    name: &'a str,
    span: Range<usize>,
    exact: bool,
}

fn tokens(text: &str) -> Vec<Token<'_>> {
    if !text.contains('@') {
        return Vec::new();
    }
    let code = code_bytes(text);
    let mut consumed = 0;
    let mut result = Vec::new();
    for (at, _) in text.match_indices('@') {
        if at < consumed
            || code[at]
            || text[..at]
                .bytes()
                .next_back()
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || b"_@.-".contains(&byte))
        {
            continue;
        }
        let after = &text[at + 1..];
        if let Some(exact) = after.strip_prefix('[').and_then(|text| text.split_once(']'))
            && !exact.0.is_empty()
            && !exact.0.chars().any(char::is_whitespace)
        {
            consumed = at + exact.0.len() + 3;
            result.push(Token {
                name: exact.0,
                span: at..consumed,
                exact: true,
            });
            continue;
        }
        let length = after
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || b"._-/".contains(byte))
            .count();
        let name = after[..length].trim_end_matches('.');
        let mut parts = name.split('/');
        if !parts.next().is_some_and(valid_name)
            || parts.next().is_some_and(|part| !valid_name(part))
            || parts.next().is_some()
            || after[name.len()..]
                .strip_prefix(':')
                .is_some_and(|tail| tail.chars().next().is_some_and(|next| !next.is_whitespace()))
        {
            continue;
        }
        let end = at + 1 + name.len();
        result.push(Token {
            name,
            span: at..end,
            exact: false,
        });
    }
    result
}

fn valid_name(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && name.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
}

fn code_bytes(text: &str) -> Vec<bool> {
    let mut masked = vec![false; text.len()];
    let mut open = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let ending = offset + line.len();
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() <= 3
            && let Some(marker @ (b'`' | b'~')) = trimmed.bytes().next()
        {
            let length = trimmed.bytes().take_while(|byte| *byte == marker).count();
            if length >= 3 {
                let info = trimmed[length..].trim();
                match open {
                    Some((fence, count)) if marker == fence && length >= count && info.is_empty() => {
                        masked[offset..ending].fill(true);
                        open = None;
                    }
                    None if marker != b'`' || !info.contains('`') => open = Some((marker, length)),
                    _ => {}
                }
            }
        }
        if open.is_some() {
            masked[offset..ending].fill(true);
        } else if !masked[offset..ending].iter().any(|byte| *byte) {
            mask_inline(line, &mut masked[offset..ending]);
        }
        offset = ending;
    }
    masked
}

fn mask_inline(line: &str, masked: &mut [bool]) {
    let mut rest = line;
    let mut offset = 0;
    while let Some(index) = rest.find('`') {
        let length = rest[index..].bytes().take_while(|byte| *byte == b'`').count();
        let body = &rest[index + length..];
        let mut next = 0;
        let end = loop {
            let Some(fence) = body[next..].find('`') else {
                break None;
            };
            let start = next + fence;
            let count = body[start..].bytes().take_while(|byte| *byte == b'`').count();
            next = start + count;
            if count == length {
                break Some(next);
            }
        };
        let used = index + length + end.unwrap_or_default();
        if end.is_some() {
            masked[offset + index..offset + used].fill(true);
        }
        rest = &rest[used..];
        offset += used;
    }
}
