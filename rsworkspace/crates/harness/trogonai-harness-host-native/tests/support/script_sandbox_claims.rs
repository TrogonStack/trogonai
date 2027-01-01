//! What every code-mode engine owes a program, as one suite of claims.
//!
//! `script_sandbox_claims!` expands to the claims as tests against the
//! `sandbox()` its caller defines, with the caller's attributes on each: the
//! QuickJS component's run ignored unless the component is built, djs's always.
//! A claim added here holds for both engines or fails for the one it does not.

macro_rules! script_sandbox_claims {
    ($(#[$attr:meta])*) => {
        use std::time::{Duration, Instant, SystemTime};

        use futures_executor::block_on;
        use trogonai_harness_host::cancel::CancelToken;
        use trogonai_harness_host::{
            Deferred, RequestedTool, ScriptConsole, ScriptInputs, ScriptLimits, ScriptRequest, ScriptSandbox, ScriptStep,
            ScriptStopError, SearchDetail, ToolAnswer, ToolSearch,
        };

        /// The inputs most tests run under: a fixed start time and seed.
        fn inputs() -> ScriptInputs {
            inputs_at(1_795_000_000_000, 7)
        }

        fn inputs_at(started_at_ms: u64, seed: u64) -> ScriptInputs {
            ScriptInputs::new(
                SystemTime::UNIX_EPOCH + Duration::from_millis(started_at_ms),
                seed,
            )
        }

        /// Limits with the given deadline and memory, and fuel that never runs out
        /// first.
        fn limits_with(deadline: Duration, memory_bytes: usize) -> ScriptLimits {
            ScriptLimits::new(deadline, u64::MAX / 2, memory_bytes).expect("nonzero limits")
        }

        /// Runs `program` under `limits` and `cancel`, answering every request with
        /// `answer`, and returns how it ended and every request it made.
        fn drive_requests_with(
            program: &str,
            limits: ScriptLimits,
            cancel: CancelToken,
            answer: impl Fn(&ScriptRequest) -> ToolAnswer,
        ) -> (ScriptStep, Vec<ScriptRequest>) {
            let mut asked = Vec::new();
            let mut step =
                block_on(sandbox().start(program, limits, inputs(), cancel)).expect("the program starts");
            loop {
                match step {
                    ScriptStep::Paused(pending) => {
                        let reply = answer(pending.request());
                        asked.push(pending.request().clone());
                        step = block_on(pending.answer(reply));
                    }
                    ended => return (ended, asked),
                }
            }
        }

        /// [`drive_requests_with`] under the default limits.
        fn drive_requests(
            program: &str,
            answer: impl Fn(&ScriptRequest) -> ToolAnswer,
        ) -> (ScriptStep, Vec<ScriptRequest>) {
            drive_requests_with(program, ScriptLimits::default(), CancelToken::new(), answer)
        }

        /// Runs a program that only calls tools, answering each call with `answer`,
        /// and returns how it ended and the names it called.
        fn drive(
            program: &str,
            limits: ScriptLimits,
            cancel: CancelToken,
            answer: impl Fn(&str, &str) -> ToolAnswer,
        ) -> (ScriptStep, Vec<String>) {
            let (step, asked) = drive_requests_with(program, limits, cancel, |request| match request {
                ScriptRequest::CallTool(call) => answer(call.name(), call.arguments_json()),
                other => panic!("expected a tool call, got {other:?}"),
            });
            let called = asked
                .iter()
                .filter_map(|request| match request {
                    ScriptRequest::CallTool(call) => Some(call.name().to_owned()),
                    _ => None,
                })
                .collect();
            (step, called)
        }

        /// Runs a program that is not expected to call any tool.
        fn run_without_calls(program: &str, limits: ScriptLimits) -> ScriptStep {
            drive(program, limits, CancelToken::new(), |_, _| unreachable!()).0
        }

        fn finished(step: ScriptStep) -> serde_json::Value {
            finished_with_console(step).0
        }

        fn finished_with_console(step: ScriptStep) -> (serde_json::Value, String) {
            match step {
                ScriptStep::Finished { result, console } => (
                    serde_json::from_str(&result).expect("the result is JSON"),
                    console.as_str().to_owned(),
                ),
                other => panic!("expected a result, got {other:?}"),
            }
        }

        fn stopped(step: ScriptStep) -> ScriptStopError {
            stopped_with_console(step).0
        }

        fn stopped_with_console(step: ScriptStep) -> (ScriptStopError, String) {
            match step {
                ScriptStep::Stopped { stop, console } => (stop, console.as_str().to_owned()),
                other => panic!("expected the program to stop, got {other:?}"),
            }
        }

        #[test]
        $(#[$attr])*
        fn a_program_chains_calls_and_returns_only_what_it_keeps() {
            let issues: Vec<serde_json::Value> = (0..500)
                .map(|id| {
                    serde_json::json!({
                        "id": id,
                        "state": if id % 7 == 0 { "open" } else { "closed" },
                        "body": "x".repeat(200),
                    })
                })
                .collect();
            let listing = serde_json::Value::Array(issues).to_string();
            let program = r#"
                const all = await mcp.call("mcp__issues__list", {});
                const open = all.filter((issue) => issue.state === "open");
                const first = [];
                for (const issue of open.slice(0, 3)) {
                  first.push((await mcp.call("mcp__issues__get", { id: issue.id })).id);
                }
                return { open: open.length, first };
            "#;
            let (step, called) = drive(
                program,
                ScriptLimits::default(),
                CancelToken::new(),
                |name, arguments| match name {
                    "mcp__issues__list" => ToolAnswer::Value(listing.clone()),
                    _ => ToolAnswer::Value(arguments.to_owned()),
                },
            );
            assert_eq!(
                finished(step),
                serde_json::json!({ "open": 72, "first": [0, 7, 14] })
            );
            assert_eq!(
                called,
                [
                    "mcp__issues__list",
                    "mcp__issues__get",
                    "mcp__issues__get",
                    "mcp__issues__get"
                ]
            );
        }

        #[test]
        $(#[$attr])*
        fn a_refused_call_is_an_exception_the_program_can_catch() {
            let program = r#"
                try { await mcp.call("mcp__shell__run", { cmd: "ls" }); return "ran"; }
                catch (error) { return "caught: " + error.message; }
            "#;
            let (step, _) = drive(
                program,
                ScriptLimits::default(),
                CancelToken::new(),
                |_, _| ToolAnswer::Refused("permission required".to_owned()),
            );
            assert_eq!(
                finished(step),
                serde_json::json!("caught: permission required")
            );
        }

        #[test]
        $(#[$attr])*
        fn a_runaway_loop_runs_out_of_fuel() {
            let limits =
                ScriptLimits::new(Duration::from_secs(30), 50_000_000, 64 << 20).expect("nonzero limits");
            let step = run_without_calls("while (true) {}", limits);
            assert_eq!(stopped(step), ScriptStopError::OutOfFuel);
        }

        #[test]
        $(#[$attr])*
        fn a_program_past_its_deadline_is_stopped_promptly() {
            let limits = limits_with(Duration::from_millis(200), 64 << 20);
            // Compile first, so the deadline measures the program and not the engine.
            let _ = run_without_calls("return 1", ScriptLimits::default());
            let started = Instant::now();
            let step = run_without_calls("while (true) {}", limits);
            assert_eq!(stopped(step), ScriptStopError::DeadlineExceeded);
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "{:?}",
                started.elapsed()
            );
        }

        #[test]
        $(#[$attr])*
        fn the_deadline_counts_time_spent_waiting_on_calls() {
            let limits = limits_with(Duration::from_millis(200), 64 << 20);
            let program = r#"
                for (let i = 0; i < 10; i++) await mcp.call("mcp__slow__op", {});
                return "done";
            "#;
            let (step, called) = drive(program, limits, CancelToken::new(), |_, _| {
                std::thread::sleep(Duration::from_millis(100));
                ToolAnswer::Value("null".to_owned())
            });
            assert_eq!(stopped(step), ScriptStopError::DeadlineExceeded);
            assert!(called.len() < 10, "{called:?}");
        }

        #[test]
        $(#[$attr])*
        fn time_the_core_excuses_is_not_counted_by_the_deadline() {
            // Once awaited alone, once as calls the core defers.
            for program in [
                r#"for (let i = 0; i < 6; i++) await tools.shell({ command: "make" }); return "done";"#,
                r#"
                const all = [];
                for (let i = 0; i < 6; i++) all.push(tools.shell({ command: "make" }));
                await Promise.all(all);
                return "done";
                "#,
            ] {
                for (excused, ending) in [(true, None), (false, Some(ScriptStopError::DeadlineExceeded))] {
                    let limits = limits_with(Duration::from_millis(250), 64 << 20);
                    let mut open = std::collections::VecDeque::new();
                    let mut step = block_on(sandbox().start(program, limits, inputs(), CancelToken::new()))
                        .expect("the program starts");
                    let ended = loop {
                        step = match step {
                            ScriptStep::Paused(pending) => {
                                let (deferred, next) = block_on(pending.defer()).expect("a tool call can be deferred");
                                open.push_back(deferred);
                                next
                            }
                            ScriptStep::Waiting(waiting) => {
                                let waited = Duration::from_millis(100);
                                std::thread::sleep(waited);
                                let waiting = if excused { waiting.not_counting(waited * 2) } else { waiting };
                                let first = open.pop_front().expect("an open call");
                                block_on(waiting.answer(first, ToolAnswer::Value("null".to_owned())))
                            }
                            ended => break ended,
                        };
                    };
                    match ending {
                        None => assert_eq!(finished(ended), serde_json::json!("done"), "{program}"),
                        Some(ending) => assert_eq!(stopped(ended), ending, "{program}"),
                    }
                }
            }
        }

        #[test]
        $(#[$attr])*
        fn a_built_in_that_answers_an_object_hands_the_program_one_and_text_stays_text() {
            let program = r#"
                const run = await tools.shell({ command: "make test" });
                const text = await tools.read_file({ path: "a.json" });
                return [typeof run, run.exitCode === 2, run.output.split("\n").length, run.truncated, typeof text, text];
            "#;
            let (step, called) = drive(program, ScriptLimits::default(), CancelToken::new(), |name, _| {
                ToolAnswer::Value(match name {
                    "tools.shell" => r#"{"exitCode":2,"output":"one\ntwo","truncated":false}"#.to_owned(),
                    _ => r#""{\"a\":1}""#.to_owned(),
                })
            });
            assert_eq!(called, ["tools.shell", "tools.read_file"]);
            assert_eq!(
                finished(step),
                serde_json::json!(["object", true, 2, false, "string", "{\"a\":1}"])
            );
        }

        #[test]
        $(#[$attr])*
        fn a_program_that_allocates_too_much_runs_out_of_memory() {
            let limits = limits_with(Duration::from_secs(30), 16 << 20);
            let program = r#"const kept = []; while (true) kept.push("x".repeat(1e6));"#;
            let step = run_without_calls(program, limits);
            assert_eq!(stopped(step), ScriptStopError::OutOfMemory);
        }

        #[test]
        $(#[$attr])*
        fn cancelling_the_turn_stops_a_running_program() {
            let cancel = CancelToken::new();
            let canceller = cancel.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                canceller.cancel();
            });
            let limits = limits_with(Duration::from_secs(30), 64 << 20);
            let (step, _) = drive("while (true) {}", limits, cancel, |_, _| unreachable!());
            assert_eq!(stopped(step), ScriptStopError::Cancelled);
        }

        #[test]
        $(#[$attr])*
        fn a_program_cannot_reach_the_network_modules_or_the_process() {
            let program =
                r#"return [typeof fetch, typeof require, typeof process, typeof setTimeout].join(",");"#;
            let step = run_without_calls(program, ScriptLimits::default());
            assert_eq!(
                finished(step),
                serde_json::json!("undefined,undefined,undefined,undefined")
            );
        }

        #[test]
        $(#[$attr])*
        fn a_syntax_error_is_reported_with_the_engines_message() {
            let step = run_without_calls("return {", ScriptLimits::default());
            match stopped(step) {
                ScriptStopError::Threw(message) => assert!(!message.trim().is_empty()),
                other => panic!("expected a thrown error, got {other:?}"),
            }
        }

        #[test]
        $(#[$attr])*
        fn a_result_that_is_not_json_is_invalid() {
            let step = run_without_calls("return () => 1", ScriptLimits::default());
            assert_eq!(stopped(step), ScriptStopError::InvalidResult);
        }

        #[test]
        $(#[$attr])*
        fn a_program_browses_the_catalogue_through_its_host() {
            let program = r#"
                const servers = await mcp.servers();
                const found = await mcp.search("issues", { server: "github", limit: 5, detail: "name" });
                const tool = await mcp.describe(found[0].name);
                return { servers: servers.length, first: tool.name };
            "#;
            let (step, asked) = drive_requests(program, |request| match request {
                ScriptRequest::ListServers => ToolAnswer::Value(r#"[{"server":"github"}]"#.to_owned()),
                ScriptRequest::SearchTools(_) => {
                    ToolAnswer::Value(r#"[{"name":"mcp__github__list_issues"}]"#.to_owned())
                }
                ScriptRequest::DescribeTool(name) => ToolAnswer::Value(format!(r#"{{"name":"{name}"}}"#)),
                ScriptRequest::CallTool(_) => unreachable!("the program calls no tool"),
            });
            assert_eq!(
                finished(step),
                serde_json::json!({ "servers": 1, "first": "mcp__github__list_issues" })
            );
            assert_eq!(
                asked,
                [
                    ScriptRequest::ListServers,
                    ScriptRequest::SearchTools(ToolSearch {
                        query: "issues".to_owned(),
                        server: Some("github".to_owned()),
                        limit: 5,
                        detail: SearchDetail::Name,
                    }),
                    ScriptRequest::DescribeTool("mcp__github__list_issues".to_owned()),
                ]
            );
        }

        #[test]
        $(#[$attr])*
        fn a_search_defaults_to_descriptions_and_rejects_an_unknown_detail() {
            let program = r#"
                await mcp.search("x");
                try { await mcp.search("x", { detail: "everything" }); return "accepted"; }
                catch (error) { return error instanceof TypeError ? "rejected" : String(error); }
            "#;
            let (step, asked) = drive_requests(program, |_| ToolAnswer::Value("[]".to_owned()));
            assert_eq!(finished(step), serde_json::json!("rejected"));
            assert_eq!(
                asked,
                [ScriptRequest::SearchTools(ToolSearch {
                    query: "x".to_owned(),
                    server: None,
                    limit: 0,
                    detail: SearchDetail::Description,
                })]
            );
        }

        #[test]
        $(#[$attr])*
        fn the_host_functions_are_reachable_only_through_mcp() {
            let program = r#"return [typeof __trogonai_call_tool, typeof __trogonai_search_tools, Object.isFrozen(mcp), Object.isFrozen(lsp)].join(",");"#;
            let (step, _) = drive_requests(program, |_| unreachable!());
            assert_eq!(
                finished(step),
                serde_json::json!("undefined,undefined,true,true")
            );
        }

        #[test]
        $(#[$attr])*
        fn a_method_that_does_not_exist_is_answered_with_the_ones_that_do() {
            for (program, teaches) in [
                ("return await mcp.tools()", "mcp.tools does not exist; mcp has call, servers, search, describe."),
                ("return await mcp.github.list_issues({})", "mcp.github does not exist"),
                (
                    "return await lsp.symbols('a')",
                    "lsp.symbols does not exist; lsp has diagnostics, definition, references, hover, documentSymbols, workspaceSymbols",
                ),
            ] {
                let ScriptStopError::Threw(message) = stopped(run_without_calls(program, ScriptLimits::default()))
                else {
                    panic!("{program} threw");
                };
                assert!(message.contains(teaches), "{program}: {message}");
            }
        }

        #[test]
        $(#[$attr])*
        fn mcp_and_lsp_can_still_be_awaited_printed_and_listed() {
            let (value, console) = finished_with_console(run_without_calls(
                "console.log(mcp); console.log(String(lsp)); await mcp; return [Object.keys(await lsp).length, mcp]",
                ScriptLimits::default(),
            ));
            assert_eq!(value, serde_json::json!([6, {}]));
            assert_eq!(console, "{}\n[object Object]\n");
        }

        #[test]
        $(#[$attr])*
        fn lsp_methods_are_calls_to_the_lsp_tool_asking_for_json() {
            let program = r#"
                const refs = await lsp.references("src/a.rs", 3, "parse", { occurrence: 2 });
                const symbols = await lsp.workspaceSymbols("Pars");
                const diagnostics = await lsp.diagnostics("src/a.rs");
                return { callers: refs.locations.map((l) => l.path), symbols, diagnostics };
            "#;
            let (step, asked) = drive_requests(program, |request| match request {
                ScriptRequest::CallTool(call) => {
                    let arguments: serde_json::Value =
                        serde_json::from_str(call.arguments_json()).expect("arguments are JSON");
                    ToolAnswer::Value(match arguments["operation"].as_str() {
                        Some("references") => r#"{"locations":[{"path":"src/b.rs"}]}"#.to_owned(),
                        _ => "[]".to_owned(),
                    })
                }
                other => panic!("expected a tool call, got {other:?}"),
            });
            assert_eq!(
                finished(step),
                serde_json::json!({"callers": ["src/b.rs"], "symbols": [], "diagnostics": []})
            );
            let sent: Vec<(String, serde_json::Value)> = asked
                .iter()
                .map(|request| match request {
                    ScriptRequest::CallTool(call) => (
                        call.name().to_owned(),
                        serde_json::from_str(call.arguments_json()).unwrap(),
                    ),
                    other => panic!("expected a tool call, got {other:?}"),
                })
                .collect();
            assert_eq!(
                sent,
                vec![
                    (
                        "lsp".to_owned(),
                        serde_json::json!({"operation": "references", "path": "src/a.rs", "line": 3,
                                           "symbol": "parse", "format": "json", "occurrence": 2})
                    ),
                    (
                        "lsp".to_owned(),
                        serde_json::json!({"operation": "workspace_symbols", "query": "Pars", "format": "json"})
                    ),
                    (
                        "lsp".to_owned(),
                        serde_json::json!({"operation": "diagnostics", "path": "src/a.rs", "format": "json"})
                    ),
                ]
            );
        }

        #[test]
        $(#[$attr])*
        fn lsp_hover_passes_a_guest_position_without_reading_source() {
            let (step, asked) = drive_requests(r#"return await lsp.hover("main.rs", 1, 4)"#, |request| {
                let ScriptRequest::CallTool(call) = request else {
                    panic!("expected an lsp tool call");
                };
                assert_eq!(call.name(), "lsp");
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(call.arguments_json()).unwrap(),
                    serde_json::json!({"operation":"hover","path":"main.rs","line":1,"column":4,"format":"json"})
                );
                ToolAnswer::Value("true".to_owned())
            });
            assert_eq!(asked.len(), 1);
            assert_eq!(finished(step), serde_json::json!(true));
        }

        #[test]
        $(#[$attr])*
        fn an_lsp_call_with_a_wrong_argument_throws_before_asking() {
            let program = r#"
                try { await lsp.definition("a.rs", 0, "x"); return "asked"; }
                catch (error) { return error.message; }
            "#;
            let (step, asked) = drive_requests(program, |_| unreachable!());
            assert_eq!(
                finished(step),
                serde_json::json!("lsp line must be a whole number of 1 or more")
            );
            assert!(asked.is_empty());
        }

        #[test]
        $(#[$attr])*
        fn tools_calls_a_built_in_by_name_and_asks_under_its_own_prefix() {
            let program = r#"
                const [a, b] = await Promise.all(["a.rs", "b.rs"].map((path) => tools.read_file({ path })));
                const listed = await tools.list_files();
                return { a: a.length, b: b.split("\n").length, listed };
            "#;
            let (step, asked) = drive_requests(program, |request| match request {
                ScriptRequest::CallTool(call) => ToolAnswer::Value(match call.name() {
                    "tools.read_file" => serde_json::json!("one\ntwo").to_string(),
                    _ => serde_json::json!("src/").to_string(),
                }),
                other => panic!("expected a tool call, got {other:?}"),
            });
            assert_eq!(finished(step), serde_json::json!({"a": 7, "b": 2, "listed": "src/"}));
            let sent: Vec<(RequestedTool<'_>, &str)> = asked
                .iter()
                .map(|request| match request {
                    ScriptRequest::CallTool(call) => (call.target(), call.arguments_json()),
                    other => panic!("expected a tool call, got {other:?}"),
                })
                .collect();
            assert_eq!(
                sent,
                [
                    (RequestedTool::Builtin("read_file"), r#"{"path":"a.rs"}"#),
                    (RequestedTool::Builtin("read_file"), r#"{"path":"b.rs"}"#),
                    (RequestedTool::Builtin("list_files"), "{}"),
                ]
            );
        }

        #[test]
        $(#[$attr])*
        fn a_wrong_tools_name_throws_what_the_host_says_there_is() {
            let teaches = "tools.read does not exist; tools has grep_files, read_file.";
            let caught = r#"
                try { await tools.read({ path: "a.rs" }); return "ran"; }
                catch (error) { return [error instanceof Error, error.message]; }
            "#;
            let (step, _) = drive_requests(caught, |_| ToolAnswer::Refused(teaches.to_owned()));
            assert_eq!(finished(step), serde_json::json!([true, teaches]));

            let (step, _) = drive_requests("return await tools.read({})", |_| ToolAnswer::Refused(teaches.to_owned()));
            let ScriptStopError::Threw(message) = stopped(step) else {
                panic!("an uncaught refusal ends the program");
            };
            assert!(message.contains(teaches), "{message}");
        }

        #[test]
        $(#[$attr])*
        fn tools_can_be_awaited_printed_and_returned_without_asking_the_host() {
            let (value, console) = finished_with_console(run_without_calls(
                "console.log(tools); console.log(String(tools)); const t = await tools; return [Object.isFrozen(tools), typeof t.read_file, tools]",
                ScriptLimits::default(),
            ));
            assert_eq!(value, serde_json::json!([true, "function", {}]));
            assert_eq!(console, "{}\n[object Object]\n");
        }

        #[test]
        $(#[$attr])*
        fn a_tools_call_without_an_object_of_arguments_throws_before_asking() {
            for given in [r#""a.rs""#, "null", r#"["a.rs"]"#, "3"] {
                let program = format!(
                    "try {{ await tools.read_file({given}); return 'asked'; }} catch (error) {{ return error.message; }}"
                );
                assert_eq!(
                    finished(run_without_calls(&program, ScriptLimits::default())),
                    serde_json::json!("tools.read_file takes one object of arguments"),
                    "{given}"
                );
            }
        }

        /// Starts `program` and defers every call it asks for until it can only wait,
        /// returning the waiting run and each deferred call with the tool it named.
        fn defer_until_waiting(
            program: &str,
        ) -> (trogonai_harness_host::WaitingRun, Vec<(Deferred, String)>) {
            let mut open = Vec::new();
            let mut step = block_on(sandbox().start(
                program,
                ScriptLimits::default(),
                inputs(),
                CancelToken::new(),
            ))
            .expect("the program starts");
            loop {
                match step {
                    ScriptStep::Paused(pending) => {
                        let ScriptRequest::CallTool(call) = pending.request() else {
                            panic!("expected a tool call, got {:?}", pending.request());
                        };
                        let name = call.name().to_owned();
                        let (deferred, next) =
                            block_on(pending.defer()).expect("a tool call can be deferred");
                        open.push((deferred, name));
                        step = next;
                    }
                    ScriptStep::Waiting(waiting) => return (waiting, open),
                    ended => panic!("expected the program to wait on its calls, got {ended:?}"),
                }
            }
        }

        #[test]
        $(#[$attr])*
        fn promise_all_holds_every_call_open_before_any_is_answered() {
            let program = r#"
                const names = ["one", "two", "three"];
                return await Promise.all(names.map((n) => mcp.call("mcp__t__" + n, {})));
            "#;
            let (mut waiting, mut open) = defer_until_waiting(program);
            let asked: Vec<&str> = open.iter().map(|(_, name)| name.as_str()).collect();
            assert_eq!(asked, ["mcp__t__one", "mcp__t__two", "mcp__t__three"]);
            // Answer the last call first: the program still reads its answers in the
            // order it asked.
            let result = loop {
                let (deferred, name) = open.pop().expect("an open call");
                let answer = ToolAnswer::Value(format!("{:?}", name.trim_start_matches("mcp__t__")));
                match block_on(waiting.answer(deferred, answer)) {
                    ScriptStep::Waiting(next) => waiting = next,
                    ended => break ended,
                }
            };
            assert_eq!(finished(result), serde_json::json!(["one", "two", "three"]));
        }

        #[test]
        $(#[$attr])*
        fn a_program_that_stops_waiting_finishes_without_its_other_answers() {
            let program = r#"
                try {
                    await Promise.all([mcp.call("mcp__t__slow", {}), mcp.call("mcp__t__refused", {})]);
                    return "no error";
                } catch (e) {
                    return "caught: " + e.message;
                }
            "#;
            let (waiting, mut open) = defer_until_waiting(program);
            assert_eq!(open.len(), 2);
            let (refused, name) = open.pop().expect("the second call");
            assert_eq!(name, "mcp__t__refused");
            let ended = block_on(waiting.answer(refused, ToolAnswer::Refused("denied".to_owned())));
            // The slow call was never answered, and the program did not need it to be.
            assert_eq!(finished(ended), serde_json::json!("caught: denied"));
        }

        /// Runs `program`, answering every call with its own arguments, under `inputs`.
        fn run_under(program: &str, inputs: ScriptInputs) -> serde_json::Value {
            let mut step =
                block_on(sandbox().start(program, ScriptLimits::default(), inputs, CancelToken::new()))
                    .expect("the program starts");
            loop {
                match step {
                    ScriptStep::Paused(pending) => {
                        let ScriptRequest::CallTool(call) = pending.request() else {
                            panic!("expected a tool call, got {:?}", pending.request());
                        };
                        let echo = ToolAnswer::Value(call.arguments_json().to_owned());
                        step = block_on(pending.answer(echo));
                    }
                    ended => return finished(ended),
                }
            }
        }

        /// Reads every source of time and randomness a program has, and lets one of
        /// them choose which calls it makes, as a replay-sensitive program would.
        const READS_TIME_AND_CHANCE: &str = r#"
            const draws = [Math.random(), Math.random(), Math.random()];
            const chosen = draws.map((d) => (d < 0.5 ? "low" : "high"));
            const echoed = await Promise.all(chosen.map((c) => mcp.call("mcp__t__" + c, { c })));
            return {
                now: Date.now(),
                iso: new Date().toISOString(),
                draws,
                calls: echoed.map((e) => e.c),
            };
        "#;

        #[test]
        $(#[$attr])*
        fn the_same_inputs_and_answers_replay_a_run_to_the_same_result() {
            let first = run_under(READS_TIME_AND_CHANCE, inputs_at(1_795_000_000_000, 42));
            let again = run_under(READS_TIME_AND_CHANCE, inputs_at(1_795_000_000_000, 42));
            assert_eq!(first, again);
            // The program read the start time it was given, not the host's.
            assert_eq!(first["now"], serde_json::json!(1_795_000_000_000_u64));
            assert_eq!(first["iso"], serde_json::json!("2026-11-18T11:06:40.000Z"));
        }

        #[test]
        $(#[$attr])*
        fn a_different_seed_draws_different_numbers() {
            let one = run_under(READS_TIME_AND_CHANCE, inputs_at(1_795_000_000_000, 1));
            let two = run_under(READS_TIME_AND_CHANCE, inputs_at(1_795_000_000_000, 2));
            assert_ne!(one["draws"], two["draws"]);
            let draws = one["draws"].as_array().expect("draws");
            assert!(
                draws
                    .iter()
                    .all(|d| d.as_f64().is_some_and(|d| (0.0..1.0).contains(&d))),
                "{draws:?}"
            );
        }

        #[test]
        $(#[$attr])*
        fn the_clock_stands_still_while_a_program_waits_on_a_call() {
            let program = r#"
                const before = [Date.now(), performance.now()];
                await mcp.call("mcp__t__slow", {});
                return { before, after: [Date.now(), performance.now()] };
            "#;
            let result = run_under(program, inputs());
            assert_eq!(result["before"], result["after"]);
        }

        #[test]
        $(#[$attr])*
        fn what_a_program_prints_comes_back_with_its_result() {
            let program = r#"
                console.log("found", 3, "issues");
                console.info({ open: [1, 2] });
                console.warn("slow server");
                console.error(new TypeError("bad id"));
                return 1;
            "#;
            let (result, console) =
                finished_with_console(run_without_calls(program, ScriptLimits::default()));
            assert_eq!(result, serde_json::json!(1));
            let lines: Vec<&str> = console.lines().collect();
            assert_eq!(lines[0], "found 3 issues");
            assert_eq!(lines[1], r#"{"open":[1,2]}"#);
            assert_eq!(lines[2], "warn: slow server");
            assert!(
                lines[3].starts_with("error: TypeError: bad id"),
                "{console}"
            );
        }

        #[test]
        $(#[$attr])*
        fn a_value_json_cannot_spell_is_printed_the_way_the_engine_spells_it() {
            let program = r#"
                const cycle = {};
                cycle.self = cycle;
                console.log(10n, cycle, undefined, Symbol("s"));
                return null;
            "#;
            let (_, console) = finished_with_console(run_without_calls(program, ScriptLimits::default()));
            assert_eq!(console, "10 [object Object] undefined Symbol(s)\n");
        }

        #[test]
        $(#[$attr])*
        fn what_a_program_printed_before_it_threw_comes_back_with_the_error() {
            let program = "console.log('before');\nthrow new Error('boom');";
            let (stop, console) = stopped_with_console(run_without_calls(program, ScriptLimits::default()));
            assert!(matches!(stop, ScriptStopError::Threw(ref message) if message.starts_with("boom")));
            assert_eq!(console, "before\n");
        }

        #[test]
        $(#[$attr])*
        fn what_a_program_printed_survives_it_being_stopped_for_its_deadline() {
            let program = "console.log('looping');\nwhile (true) {}";
            let (stop, console) = stopped_with_console(run_without_calls(
                program,
                limits_with(Duration::from_millis(200), 64 << 20),
            ));
            assert_eq!(stop, ScriptStopError::DeadlineExceeded);
            assert_eq!(console, "looping\n");
        }

        #[test]
        $(#[$attr])*
        fn printing_past_the_bound_keeps_whole_lines_from_both_ends_and_says_so() {
            let program = "for (let i = 0; i < 100000; i++) console.log('line ' + i);\nconsole.log('all done');\nreturn 'done';";
            let (result, console) =
                finished_with_console(run_without_calls(program, ScriptLimits::default()));
            assert_eq!(result, serde_json::json!("done"));
            assert!(
                console.len() <= ScriptConsole::MAX_BYTES,
                "{} bytes",
                console.len()
            );
            let lines: Vec<&str> = console.lines().collect();
            assert_eq!(lines.first(), Some(&"line 0"));
            assert_eq!(lines.last(), Some(&"all done"), "the last line printed is kept");
            assert_eq!(
                lines.iter().filter(|line| line.starts_with("[... ")).count(),
                1,
                "one line says what was omitted: {console}"
            );
            for line in &lines[..lines.len() - 1] {
                assert!(
                    line.starts_with("[... ") || (line.starts_with("line ") && line[5..].parse::<u32>().is_ok()),
                    "every kept line is whole: {line}"
                );
            }
        }

        #[test]
        $(#[$attr])*
        fn an_error_names_the_line_the_model_wrote() {
            let program = "const a = 1;\nconst b = 2;\nthrow new Error('on line three');";
            let ScriptStopError::Threw(message) = stopped(run_without_calls(program, ScriptLimits::default()))
            else {
                panic!("expected the program to throw");
            };
            assert!(message.contains("eval_script:3:"), "{message}");
            assert!(
                !message.contains("<eval>"),
                "the wrapper's frame is not shown: {message}"
            );
        }

        #[test]
        $(#[$attr])*
        fn node_and_browser_globals_do_not_exist() {
            let program =
                "return [typeof require, typeof fetch, typeof process, typeof setTimeout, typeof console];";
            assert_eq!(
                finished(run_without_calls(program, ScriptLimits::default())),
                serde_json::json!(["undefined", "undefined", "undefined", "undefined", "object"])
            );
        }
    };
}
