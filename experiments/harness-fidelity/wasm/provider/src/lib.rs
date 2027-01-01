wit_bindgen::generate!({path: "../wit", world: "scripted"});
use exports::trogon::trial::provider::{Guest, Invocation, Reply, Script};
use serde_json::json;

struct Scripted;
export!(Scripted);

fn call(name: &str, args: serde_json::Value) -> Reply {
    Reply::Call(Invocation {
        name: name.into(),
        arguments: args.to_string(),
    })
}

impl Guest for Scripted {
    fn respond(
        scenario: Script,
        step: u32,
        tools: Vec<String>,
        messages: String,
    ) -> Result<Reply, String> {
        // Advice stays independent of the task script and the live workspace grant.
        if tools == ["permission_decision"] {
            return Ok(call("permission_decision", json!({"decision":"caution"})));
        }
        let offered = |name: &str| tools.iter().any(|tool| tool == name);
        let command = |cmd: &str| {
            if offered("bash") {
                call(
                    "bash",
                    json!({"command":cmd, "description":"Inspect or update the configuration"}),
                )
            } else {
                call("shell", json!({"command":cmd, "action":"run"}))
            }
        };
        if step > 4 {
            return Err("script exhausted".into());
        }
        if matches!(scenario, Script::Compact) {
            return Ok(Reply::Answer(
                if step == 2 {
                    "COMPACTED-PORT"
                } else {
                    "Acknowledged."
                }
                .into(),
            ));
        }
        if matches!(scenario, Script::Recall) {
            if !messages.contains("port=8080") || !messages.contains("debug=false") {
                return Err("prior verification missing from conversation".into());
            }
            return Ok(Reply::Answer(
                "The port changed to 8080 and debugging was disabled.".into(),
            ));
        }
        let done = || Reply::Answer("Configuration updated and verified.".into());
        if matches!(scenario, Script::Premature) {
            return Ok(done());
        }
        if matches!(scenario, Script::LongOutput) {
            return Ok(if step == 0 {
                command("cat long.txt")
            } else {
                done()
            });
        }
        Ok(match step {
            0 if offered("read") => call("read", json!({"path":"app.conf"})),
            0 => command("cat app.conf"),
            1 if offered("edit") => {
                let old = if matches!(scenario, Script::Overlap) {
                    "port=3000"
                } else {
                    "debug=true"
                };
                call(
                    "edit",
                    json!({"path":"app.conf","edits":[
                        {"oldText":"port=3000","newText":"port=8080"},
                        {"oldText":old,"newText":"debug=false"}
                    ]}),
                )
            }
            1 => command("sed -i 's/port=3000/port=8080/;s/debug=true/debug=false/' app.conf"),
            2 => command("grep -Fx 'port=8080' app.conf && grep -Fx 'debug=false' app.conf"),
            _ => done(),
        })
    }
}
