use axum::body::Bytes;
use futures_util::{StreamExt, stream};
use serde_json::Value;
use trogonai_harness_gateway::primary_relay_sse;

pub(super) struct Completion {
    pub(super) id: String,
    pub(super) model: String,
    pub(super) output: String,
}

/// The caller has confirmed transport EOF. Only one terminal snapshot may
/// supply the signed text, and any earlier text must agree with that snapshot.
pub(super) async fn completed(bytes: &[u8]) -> Option<Completion> {
    let events = [
        b"data: [DONE]\n\n".as_slice(),
        b"data: [DONE]\r\n\r\n",
        b"data: [DONE]\r\r",
    ]
    .into_iter()
    .find_map(|suffix| bytes.strip_suffix(suffix))
    .unwrap_or(bytes);
    let body = stream::iter([Ok(Bytes::copy_from_slice(events))]);
    let mut frames = std::pin::pin!(primary_relay_sse(Box::pin(body)));
    let mut message = Message::default();
    while let Some(frame) = frames.next().await {
        let frame = frame.ok()?;
        message.check_frame(&frame)?;
        let kind = frame["type"].as_str()?;
        if kind == "response.completed" {
            let answer = message.finish(&frame["response"])?;
            return frames.next().await.is_none().then_some(answer);
        }
        message.advance(kind, &frame)?;
    }
    None
}

#[derive(Default, PartialEq, PartialOrd)]
enum Phase {
    #[default]
    Start,
    Created,
    InProgress,
    Reasoning,
    Item,
    Part,
    Text,
    TextDone,
    PartDone,
    ItemDone,
}

#[derive(Default)]
struct Message {
    phase: Phase,
    sequence: Option<u64>,
    id: Option<String>,
    model: Option<String>,
    item_id: Option<String>,
    output_index: Option<u64>,
    text: Option<String>,
}

impl Message {
    fn check_frame(&mut self, frame: &Value) -> Option<()> {
        if let Some(sequence) = frame.get("sequence_number") {
            let next = sequence.as_u64()?;
            if self.sequence.replace(next).is_some_and(|last| last >= next) {
                return None;
            }
        }
        let response = &frame["response"];
        if !frame["error"].is_null()
            || !response["error"].is_null()
            || !response["incomplete_details"].is_null()
            || response.get("object").is_some_and(|object| object != "response")
        {
            return None;
        }
        agree(&mut self.id, response.get("id"))?;
        agree(&mut self.model, response.get("model"))
    }

    fn advance(&mut self, kind: &str, frame: &Value) -> Option<()> {
        let response = &frame["response"];
        let item = &frame["item"];
        if response.get("status").is_some_and(|status| status != "in_progress")
            || response
                .get("output")
                .is_some_and(|output| !output.as_array().is_some_and(Vec::is_empty))
        {
            return None;
        }
        self.phase = match kind {
            "response.created" if self.phase == Phase::Start && response.is_object() => Phase::Created,
            "response.in_progress" if self.phase < Phase::InProgress && response.is_object() => Phase::InProgress,
            "response.output_item.added" | "response.output_item.done"
                if self.phase <= Phase::Reasoning && valid_reasoning(item, kind.ends_with(".done")) =>
            {
                Phase::Reasoning
            }
            "response.reasoning_text.delta"
            | "response.reasoning_text.done"
            | "response.reasoning_summary_part.added"
            | "response.reasoning_summary_part.done"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_summary_text.done"
                if self.phase <= Phase::Reasoning && reasoning_content(kind, frame) =>
            {
                Phase::Reasoning
            }
            _ => {
                agree(&mut self.item_id, frame.get("item_id"))?;
                if let Some(index) = frame.get("output_index") {
                    self.index(index.as_u64()?)?;
                }
                if frame.get("content_index").is_some_and(|i| i.as_u64() != Some(0)) {
                    return None;
                }
                self.output(kind, frame)?
            }
        };
        Some(())
    }

    fn output(&mut self, kind: &str, frame: &Value) -> Option<Phase> {
        let item = &frame["item"];
        let part = &frame["part"];
        match kind {
            "response.output_item.added" if self.phase < Phase::Item => {
                agree(&mut self.item_id, item.get("id"))?;
                (assistant(item) && item["status"] == "in_progress" && item["content"].as_array()?.is_empty())
                    .then_some(Phase::Item)
            }
            "response.content_part.added" if self.phase < Phase::Part && text(part)?.is_empty() => Some(Phase::Part),
            "response.output_text.delta" if self.phase <= Phase::Text => {
                self.text.get_or_insert_default().push_str(frame["delta"].as_str()?);
                Some(Phase::Text)
            }
            "response.output_text.done" if self.phase < Phase::TextDone => {
                self.snapshot(frame["text"].as_str()?)?;
                Some(Phase::TextDone)
            }
            "response.content_part.done" if self.phase < Phase::PartDone => {
                self.snapshot(text(part)?)?;
                Some(Phase::PartDone)
            }
            "response.output_item.done" if self.phase < Phase::ItemDone => {
                self.message(item)?;
                Some(Phase::ItemDone)
            }
            _ => None,
        }
    }

    fn index(&mut self, index: u64) -> Option<()> {
        (*self.output_index.get_or_insert(index) == index).then_some(())
    }

    fn snapshot(&mut self, output: &str) -> Option<()> {
        (self.text.get_or_insert_with(|| output.to_owned()) == output).then_some(())
    }

    fn message(&mut self, item: &Value) -> Option<()> {
        agree(&mut self.item_id, item.get("id"))?;
        let [part] = item["content"].as_array()?.as_slice() else {
            return None;
        };
        if !assistant(item) || item["status"] != "completed" {
            return None;
        }
        self.snapshot(text(part)?)
    }

    fn finish(&mut self, response: &Value) -> Option<Completion> {
        let (item, reasoning) = response["output"].as_array()?.split_last()?;
        if response["status"] != "completed" || !reasoning.iter().all(|item| valid_reasoning(item, true)) {
            return None;
        }
        self.index(reasoning.len() as u64)?;
        self.message(item)?;
        Some(Completion {
            id: response["id"].as_str()?.to_owned(),
            model: response["model"].as_str()?.to_owned(),
            output: self.text.take().filter(|text| !text.trim().is_empty())?,
        })
    }
}

fn agree(seen: &mut Option<String>, value: Option<&Value>) -> Option<()> {
    if let Some(value) = value {
        let value = value.as_str()?;
        if value.is_empty()
            || value.len() > 256
            || !value.bytes().all(|b| b.is_ascii_graphic())
            || seen.get_or_insert_with(|| value.to_owned()) != value
        {
            return None;
        }
    }
    Some(())
}

fn valid_reasoning(item: &Value, done: bool) -> bool {
    let status = if done { "completed" } else { "in_progress" };
    item["type"] == "reasoning" && item["error"].is_null() && (item["status"].is_null() || item["status"] == status)
}

fn reasoning_content(kind: &str, frame: &Value) -> bool {
    if kind.contains("summary_part") {
        frame["part"]["type"] == "summary_text" && frame["part"]["text"].is_string()
    } else if kind.ends_with(".delta") {
        frame["delta"].is_string()
    } else {
        frame["text"].is_string()
    }
}

fn assistant(item: &Value) -> bool {
    item["type"] == "message"
        && item["role"] == "assistant"
        && item["error"].is_null()
        && (item["phase"].is_null() || item["phase"] == "final_answer")
}

fn text(part: &Value) -> Option<&str> {
    (part["type"] == "output_text" && part["error"].is_null() && part["refusal"].is_null())
        .then(|| part["text"].as_str())?
}

#[cfg(test)]
mod tests;
