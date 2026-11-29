use arbitrary::Arbitrary;
use trogonai_harness_contracts::provider::StreamEvent;

use crate::generated::{Text, cut_at_character_boundaries, json_string};

#[derive(Debug, Clone, Arbitrary)]
pub struct Turn {
    reasoning: Text,
    reasoning_cuts: Vec<u8>,
    text: Text,
    text_cuts: Vec<u8>,
    call: Option<Call>,
    ascii_only: bool,
    heartbeats: Vec<u8>,
    read_size: u8,
    send_done: bool,
}

#[derive(Debug, Clone, Arbitrary)]
pub struct Call {
    path: Text,
    cuts: Vec<u8>,
}

pub struct Expected {
    pub reasoning: Vec<String>,
    pub content: Vec<String>,
    pub arguments: Option<(String, Vec<String>)>,
}

pub struct Wire {
    pub expected: Expected,
    pub events: Vec<String>,
}

impl Turn {
    pub fn read_size(&self) -> usize {
        usize::from(self.read_size) % 97 + 1
    }

    pub fn with_heartbeats(&self, events: &[String]) -> String {
        let mut body = String::new();
        for (index, event) in events.iter().enumerate() {
            if self.heartbeats.get(index).is_some_and(|heartbeat| heartbeat % 3 == 0) {
                body.push_str(": keep-alive\n\n");
            }
            body.push_str(event);
        }
        body
    }

    fn pieces(&self) -> (Vec<String>, Vec<String>) {
        let own = |pieces: Vec<&str>| pieces.into_iter().map(str::to_owned).collect();
        (
            own(cut_at_character_boundaries(
                &self.reasoning.render(),
                &self.reasoning_cuts,
            )),
            own(cut_at_character_boundaries(&self.text.render(), &self.text_cuts)),
        )
    }

    fn arguments(&self) -> Option<(String, Vec<String>)> {
        let call = self.call.as_ref()?;
        let arguments = serde_json::json!({ "path": call.path.render() }).to_string();
        let fragments = cut_at_character_boundaries(&arguments, &call.cuts)
            .into_iter()
            .map(str::to_owned)
            .collect();
        Some((arguments, fragments))
    }

    pub fn gateway(&self) -> Wire {
        let (reasoning, content) = self.pieces();
        let ascii = self.ascii_only;
        let mut events = Vec::new();
        let mut push = |json: String| events.push(format!("data: {json}\n\n"));
        for piece in &reasoning {
            push(format!(
                "{{\"type\":\"reasoning-delta\",\"id\":\"r1\",\"delta\":{}}}",
                json_string(piece, ascii)
            ));
        }
        for piece in &content {
            push(format!(
                "{{\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":{}}}",
                json_string(piece, ascii)
            ));
        }
        let arguments = self.arguments();
        if let Some((whole, fragments)) = &arguments {
            push("{\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"read_file\"}".to_owned());
            for fragment in fragments {
                push(format!(
                    "{{\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":{}}}",
                    json_string(fragment, ascii)
                ));
            }
            push("{\"type\":\"tool-input-end\",\"id\":\"c1\"}".to_owned());
            push(format!(
                "{{\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"read_file\",\"input\":{whole}}}"
            ));
        }
        let reason = if arguments.is_some() { "tool-calls" } else { "stop" };
        push(format!(
            "{{\"type\":\"finish\",\"finishReason\":{{\"unified\":\"{reason}\"}}}}"
        ));
        if self.send_done {
            events.push("data: [DONE]\n\n".to_owned());
        }
        Wire {
            expected: Expected {
                reasoning,
                content,
                arguments,
            },
            events,
        }
    }

    pub fn chat_completions(&self) -> Wire {
        let (reasoning, content) = self.pieces();
        let ascii = self.ascii_only;
        let mut events = Vec::new();
        let mut push = |json: String| events.push(format!("data: {json}\n\n"));
        for piece in &reasoning {
            push(format!(
                "{{\"choices\":[{{\"index\":0,\"delta\":{{\"reasoning_content\":{}}}}}]}}",
                json_string(piece, ascii)
            ));
        }
        for piece in &content {
            push(format!(
                "{{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":{}}}}}]}}",
                json_string(piece, ascii)
            ));
        }
        let arguments = self.arguments();
        if let Some((_, fragments)) = &arguments {
            for (index, fragment) in fragments.iter().enumerate() {
                let identity = if index == 0 {
                    "\"id\":\"q-call\",\"type\":\"function\","
                } else {
                    ""
                };
                let name = if index == 0 { "\"name\":\"read_file\"," } else { "" };
                push(format!(
                    "{{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,{identity}\"function\":{{{name}\"arguments\":{}}}}}]}}}}]}}",
                    json_string(fragment, ascii)
                ));
            }
        }
        let reason = if arguments.is_some() { "tool_calls" } else { "stop" };
        push(format!(
            "{{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"{reason}\"}}]}}"
        ));
        events.push("data: [DONE]\n\n".to_owned());
        Wire {
            expected: Expected {
                reasoning,
                content,
                arguments,
            },
            events,
        }
    }
}

pub fn assert_turn_matches(events: &[StreamEvent], expected: &Expected) {
    let mut reasoning = Vec::new();
    let mut content = Vec::new();
    let mut started = 0;
    let mut arguments = String::new();
    let mut finished = None;
    for event in events {
        match event {
            StreamEvent::Reasoning(delta) => reasoning.push(delta.clone()),
            StreamEvent::Content(delta) => content.push(delta.clone()),
            StreamEvent::ToolCallStarted { name, .. } => {
                assert_eq!(name.as_str(), "read_file");
                started += 1;
            }
            StreamEvent::ToolArguments { chunk, .. } => arguments.push_str(chunk),
            StreamEvent::Finished(completion) => {
                assert!(finished.is_none(), "one completion per turn");
                finished = Some(completion);
            }
        }
    }
    assert_eq!(reasoning, expected.reasoning);
    assert_eq!(content, expected.content);
    let completion = finished.expect("a turn that settles");
    assert!(matches!(events.last(), Some(StreamEvent::Finished(_))));
    let whole_text = expected.content.concat();
    assert_eq!(completion.content.as_deref().unwrap_or_default(), whole_text);
    match &expected.arguments {
        Some((whole, _)) => {
            assert_eq!(started, 1);
            assert_eq!(&arguments, whole);
            assert_eq!(completion.tool_calls.len(), 1);
            assert_eq!(completion.tool_calls[0].name.as_str(), "read_file");
            assert_eq!(&completion.tool_calls[0].arguments_json, whole);
        }
        None => {
            assert_eq!(started, 0);
            assert!(arguments.is_empty());
            assert!(completion.tool_calls.is_empty());
        }
    }
}
