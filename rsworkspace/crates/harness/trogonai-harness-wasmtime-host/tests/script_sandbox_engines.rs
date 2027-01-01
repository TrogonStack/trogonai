//! The QuickJS component and djs, side by side: one program, one seed and one
//! set of answers end the same way in both.
//!
//! These need `target/components/trogonai-script-sandbox.wasm`, which
//! `mise run harness:component-script-sandbox` builds with wasi-sdk, so they are
//! ignored by default; run them with `--ignored` after building it.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use futures_executor::block_on;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::{
    ScriptInputs, ScriptLimits, ScriptRequest, ScriptSandbox, ScriptStep, ScriptStopError, ToolAnswer,
};
use trogonai_harness_host_native::script_sandbox::WasmScriptSandbox;
use trogonai_harness_script_djs::DjsScriptSandbox;

fn engines() -> [(&'static str, Box<dyn ScriptSandbox>); 2] {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/components/trogonai-script-sandbox.wasm");
    let quickjs = WasmScriptSandbox::from_file(&path).expect("needs target/components/trogonai-script-sandbox.wasm");
    let djs = DjsScriptSandbox::new().expect("the djs setup builds");
    [("quickjs", Box::new(quickjs)), ("djs", Box::new(djs))]
}

/// How a run ended, every request it made, and what it printed, without stack
/// frames: a thrown message keeps only its first line, and printed lines that
/// are frames of a printed error are left out. Each engine spells frames its
/// own way (which column a call is at, and whether the wrapper's frame shows),
/// and both name the line the model wrote
/// ([`both_engines_name_the_line_the_model_wrote`]).
#[derive(Debug, PartialEq)]
struct Outcome {
    ended: Result<serde_json::Value, ScriptStopError>,
    asked: Vec<ScriptRequest>,
    console: String,
}

/// The host's side of every run: a tool call is answered with its own
/// arguments unless the tool is named `refuse`; catalogue lookups get one
/// fixed answer each.
fn answer(request: &ScriptRequest) -> ToolAnswer {
    match request {
        ScriptRequest::CallTool(call) if call.name() == "refuse" => {
            ToolAnswer::Refused("denied by the rules".to_owned())
        }
        ScriptRequest::CallTool(call) => ToolAnswer::Value(call.arguments_json().to_owned()),
        ScriptRequest::ListServers => ToolAnswer::Value(r#"[{"server":"github"}]"#.to_owned()),
        ScriptRequest::SearchTools(_) => ToolAnswer::Value(r#"[{"name":"mcp__github__list_issues"}]"#.to_owned()),
        ScriptRequest::DescribeTool(name) => ToolAnswer::Value(format!(r#"{{"name":"{name}"}}"#)),
    }
}

fn run(sandbox: &dyn ScriptSandbox, program: &str, seed: u64) -> Outcome {
    let inputs = ScriptInputs::new(SystemTime::UNIX_EPOCH + Duration::from_millis(1_795_000_000_000), seed);
    let mut asked = Vec::new();
    let mut step = block_on(sandbox.start(program, ScriptLimits::default(), inputs, CancelToken::new()))
        .expect("the program starts");
    loop {
        step = match step {
            ScriptStep::Paused(pending) => {
                asked.push(pending.request().clone());
                let reply = answer(pending.request());
                block_on(pending.answer(reply))
            }
            ScriptStep::Finished { result, console } => {
                return Outcome {
                    ended: Ok(serde_json::from_str(&result).expect("the result is JSON")),
                    asked,
                    console: without_frames(console.as_str()),
                };
            }
            ScriptStep::Stopped { stop, console } => {
                let stop = match stop {
                    ScriptStopError::Threw(message) => {
                        ScriptStopError::Threw(message.lines().next().unwrap_or_default().to_owned())
                    }
                    other => other,
                };
                return Outcome {
                    ended: Err(stop),
                    asked,
                    console: without_frames(console.as_str()),
                };
            }
            ScriptStep::Waiting(_) => panic!("no call was deferred, so nothing waits"),
        };
    }
}

fn without_frames(console: &str) -> String {
    console
        .lines()
        .filter(|line| !line.starts_with("    at "))
        .map(|line| format!("{line}\n"))
        .collect()
}

/// The messages djs words differently from QuickJS-NG, as (QuickJS, djs). A
/// model reads either the same way; one not listed here fails the comparison,
/// so a new difference is a decision rather than a drift.
const KNOWN_WORDINGS: &[(&str, &str)] = &[
    (
        "BigInt are forbidden in JSON.stringify",
        "Do not know how to serialize a BigInt",
    ),
    ("undefinedName is not defined", "'undefinedName' is not defined"),
];

/// Whether `quickjs` and `djs` differ at most in a message listed in
/// [`KNOWN_WORDINGS`].
fn agree(quickjs: &Outcome, djs: &Outcome) -> bool {
    if quickjs == djs {
        return true;
    }
    let (Err(ScriptStopError::Threw(want)), Err(ScriptStopError::Threw(got))) = (&quickjs.ended, &djs.ended) else {
        return false;
    };
    KNOWN_WORDINGS.contains(&(want.as_str(), got.as_str()))
        && quickjs.asked == djs.asked
        && quickjs.console == djs.console
}

/// Programs the way models write them, and the edges they reach by accident.
const PROGRAMS: &[&str] = &[
    // Chance and time, which a replay must reproduce.
    r#"return { draws: [Math.random(), Math.random(), Math.random()], now: Date.now(),
                iso: new Date().toISOString(), elapsed: performance.now() };"#,
    // Calls in sequence and at once, and what comes back from them.
    r#"const a = await mcp.call("mcp__t__one", { n: 1 });
       const [b, c] = await Promise.all([mcp.call("mcp__t__two", { n: 2 }), mcp.call("mcp__t__three", { n: 3 })]);
       return a.n + b.n + c.n;"#,
    // A refusal caught, and one let through.
    r#"try { await mcp.call("refuse", {}); } catch (e) { console.log("caught", e.message); }
       await mcp.call("refuse", {});"#,
    // The catalogue.
    r#"const servers = await mcp.servers();
       const found = await mcp.search("issues", { server: "github", limit: 5, detail: "name" });
       return [servers.length, (await mcp.describe(found[0].name)).name];"#,
    // Arguments the surface rejects before asking the host.
    r#"const why = [];
       for (const f of [() => mcp.search("x", { detail: "all" }), () => mcp.search("x", { limit: -1 }),
                        () => lsp.hover("a.rs", 0, "x"), () => lsp.diagnostics(3), () => mcp.call(7)]) {
         try { await f(); why.push("asked"); } catch (e) { why.push(e.constructor.name + ": " + e.message); }
       }
       return why;"#,
    // `lsp`, which is a call to the `lsp` tool.
    r#"return await lsp.hover("src/a.rs", 3, 4);"#,
    r#"return await lsp.definition("src/a.rs", 3, 0);"#,
    r#"return await lsp.references("src/a.rs", 3, "parse", { occurrence: 2 });"#,
    // Printing, including values JSON cannot spell.
    r#"const cycle = {}; cycle.self = cycle;
       console.log("found", 3, { open: [1, 2] }, 10n, cycle, undefined, null);
       console.warn("slow"); console.error(new RangeError("bad"));
       return null;"#,
    // Printing past the bound.
    r#"for (let i = 0; i < 2000; i++) console.log("line " + i); return "done";"#,
    // Results that are and are not JSON.
    r#"return () => 1;"#,
    r#"return undefined;"#,
    r#"return 10n;"#,
    r#"return { nested: [1, "two", { three: null }], when: new Date(0) };"#,
    // Throws of each shape.
    "const a = 1;\nconst b = 2;\nthrow new Error('on line three');",
    r#"throw "a plain string";"#,
    r#"null.property;"#,
    r#"return {"#,
    r#"undefinedName + 1;"#,
    // The language a model leans on.
    r#"const m = new Map([["a", 1]]); const s = new Set([1, 1, 2]);
       const text = "Ünïcödé 🎉".normalize("NFD").length;
       return { m: [...m], s: [...s], text, sorted: [3, 1, 2].toSorted(), grouped: Object.groupBy([1, 2, 3], (n) => (n % 2 ? "odd" : "even")),
                re: "a1b22c333".match(/\d+/g), fixed: (0.1 + 0.2).toFixed(10), json: JSON.parse('{"x":[1]}') };"#,
    // Globals a program must not find.
    r#"return [typeof require, typeof fetch, typeof process, typeof setTimeout, typeof __run,
               typeof __callTool, Object.isFrozen(mcp), Object.isFrozen(lsp), Object.isFrozen(console)];"#,
];

#[test]
#[ignore = "needs target/components/trogonai-script-sandbox.wasm; run mise run harness:component-script-sandbox"]
fn every_program_ends_the_same_way_in_both_engines() {
    let [(_, quickjs), (_, djs)] = engines();
    let mut differ = Vec::new();
    for program in PROGRAMS {
        for seed in [7, 42] {
            let want = run(quickjs.as_ref(), program, seed);
            let got = run(djs.as_ref(), program, seed);
            if !agree(&want, &got) {
                differ.push(format!(
                    "{program}\n  seed {seed}\n  quickjs: {want:?}\n  djs:     {got:?}"
                ));
            }
        }
    }
    assert!(differ.is_empty(), "{}", differ.join("\n\n"));
}

#[test]
#[ignore = "needs target/components/trogonai-script-sandbox.wasm; run mise run harness:component-script-sandbox"]
fn both_engines_name_the_line_the_model_wrote() {
    let program = "const a = 1;\nconst b = 2;\nthrow new Error('on line three');";
    for (name, engine) in engines() {
        let inputs = ScriptInputs::new(SystemTime::UNIX_EPOCH, 7);
        let step = block_on(engine.start(program, ScriptLimits::default(), inputs, CancelToken::new()))
            .expect("the program starts");
        let ScriptStep::Stopped {
            stop: ScriptStopError::Threw(message),
            ..
        } = step
        else {
            panic!("{name}: expected the program to throw, got {step:?}");
        };
        assert!(message.contains("eval_script:3:"), "{name}: {message}");
    }
}

/// Times both engines on fifty tool calls, made in sequence and at once.
#[test]
#[ignore = "benchmark; needs the QuickJS component; run with --ignored --nocapture --release"]
fn bench_both_engines_on_fifty_tool_calls() {
    const SEQUENTIAL: &str = r#"
        let sum = 0;
        for (let i = 0; i < 50; i++) sum += (await mcp.call("mcp__t__echo", { i, q: "item" + i })).i;
        return sum;
    "#;
    const CONCURRENT: &str = r#"
        const all = await Promise.all(Array.from({ length: 50 }, (_, i) => mcp.call("mcp__t__echo", { i })));
        return all.reduce((sum, r) => sum + r.i, 0);
    "#;
    for (name, engine) in engines() {
        for (shape, program) in [("sequential", SEQUENTIAL), ("concurrent", CONCURRENT)] {
            let runs = 20;
            let began = Instant::now();
            for _ in 0..runs {
                let outcome = run(engine.as_ref(), program, 7);
                assert_eq!(outcome.ended, Ok(serde_json::json!(1225)));
            }
            println!("{name} {shape}: {:?} per run", began.elapsed() / runs);
        }
    }
}
