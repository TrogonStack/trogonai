use super::*;

const METADATA: &str = r#"{"io.modelcontextprotocol/related-task":{"taskId":"trogonai-test"}}"#;

#[test]
fn a_completion_answer_carries_its_values_total_and_whether_more_remain() {
    let result = parse_result(
        r#"{"jsonrpc":"2.0","id":1,"result":{"completion":{"values":["alpha","beta"],"total":3,"hasMore":true}}}"#,
        Protocol::Modern,
        &Limits::default(),
    )
    .expect("a well-formed completion result is readable");
    assert_eq!(result.values, vec!["alpha".to_owned(), "beta".to_owned()]);
    assert_eq!(result.total, Some(3));
    assert_eq!(result.has_more, Some(true));
}

#[test]
fn a_total_and_a_has_more_are_optional_but_must_be_what_they_claim() {
    let result = parse_result(
        r#"{"jsonrpc":"2.0","id":1,"result":{"completion":{"values":[]}}}"#,
        Protocol::Modern,
        &Limits::default(),
    )
    .expect("a completion may suggest nothing");
    assert!(result.values.is_empty());
    assert_eq!(result.total, None);
    assert_eq!(result.has_more, None);

    for response in [
        r#"{"jsonrpc":"2.0","id":1,"result":{"completion":{"values":[],"total":-1}}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"completion":{"values":[],"total":"3"}}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"completion":{"values":[],"hasMore":"yes"}}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"completion":{}}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
    ] {
        assert_eq!(
            parse_result(response, Protocol::Modern, &Limits::default()),
            Err(Error::InvalidResult),
            "{response}",
        );
    }
}

#[test]
fn a_picker_is_refused_rather_than_trimmed_when_it_does_not_fit() {
    let too_many = Limits {
        max_values: 1,
        ..Default::default()
    };
    assert_eq!(
        parse_result(
            r#"{"jsonrpc":"2.0","id":2,"result":{"completion":{"values":["a","b"]}}}"#,
            Protocol::Modern,
            &too_many,
        ),
        Err(Error::CompletionLimitExceeded),
    );

    let too_long = Limits {
        max_total_value_bytes: 4,
        ..Default::default()
    };
    assert_eq!(
        parse_result(
            r#"{"jsonrpc":"2.0","id":3,"result":{"completion":{"values":["alpha","beta"]}}}"#,
            Protocol::Modern,
            &too_long,
        ),
        Err(Error::CompletionByteLimitExceeded),
    );

    let one_too_long = Limits {
        max_value_bytes: 2,
        ..Default::default()
    };
    assert_eq!(
        parse_result(
            r#"{"jsonrpc":"2.0","id":4,"result":{"completion":{"values":["alpha"]}}}"#,
            Protocol::Modern,
            &one_too_long,
        ),
        Err(Error::CompletionByteLimitExceeded),
    );
    assert_eq!(
        parse_result(
            r#"{"jsonrpc":"2.0","id":5,"result":{"completion":{"values":[7]}}}"#,
            Protocol::Modern,
            &Limits::default(),
        ),
        Err(Error::CompletionByteLimitExceeded),
    );
}

#[test]
fn a_server_error_stays_an_error_and_everything_else_is_a_bad_result() {
    assert_eq!(
        parse_result(
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"no completions"}}"#,
            Protocol::Modern,
            &Limits::default(),
        ),
        Err(Error::ProtocolFailure),
    );
    assert_eq!(
        parse_result("not json", Protocol::Modern, &Limits::default()),
        Err(Error::InvalidEnvelope),
    );
}

#[test]
fn a_request_names_what_is_being_completed_and_what_has_been_typed() {
    let prompt = build_request(
        1,
        Protocol::Modern,
        Reference::Prompt("review"),
        Argument {
            name: "focus",
            value: "sec",
        },
        &[Argument {
            name: "language",
            value: "rust",
        }],
        &Limits::default(),
        METADATA,
    )
    .expect("a named prompt argument is completable");
    assert_eq!(
        prompt,
        concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"completion/complete","params":{"#,
            r#""_meta":{"io.modelcontextprotocol/related-task":{"taskId":"trogonai-test"}},"#,
            r#""ref":{"type":"ref/prompt","name":"review"},"#,
            r#""argument":{"name":"focus","value":"sec"},"#,
            r#""context":{"arguments":{"language":"rust"}}}}"#,
        )
    );

    let template = build_request(
        2,
        Protocol::Legacy,
        Reference::ResourceTemplate("db:///{table}/{id}"),
        Argument {
            name: "table",
            value: "us",
        },
        &[],
        &Limits::default(),
        METADATA,
    )
    .expect("a template variable is completable");
    assert_eq!(
        template,
        concat!(
            r#"{"jsonrpc":"2.0","id":2,"method":"completion/complete","params":{"#,
            r#""ref":{"type":"ref/resource","uri":"db:///{table}/{id}"},"#,
            r#""argument":{"name":"table","value":"us"}}}"#,
        )
    );
}

#[test]
fn a_request_nobody_could_answer_is_not_sent() {
    let ask = |reference, argument, context: &[Argument<'_>], limits: &Limits| {
        build_request(1, Protocol::Modern, reference, argument, context, limits, METADATA)
    };
    let focus = Argument {
        name: "focus",
        value: "sec",
    };
    assert_eq!(
        ask(Reference::Prompt(""), focus, &[], &Limits::default()),
        Err(Error::InvalidReference),
    );
    assert_eq!(
        ask(
            Reference::Prompt("review"),
            Argument { name: "", value: "sec" },
            &[],
            &Limits::default(),
        ),
        Err(Error::InvalidArgument),
    );

    let language = Argument {
        name: "language",
        value: "rust",
    };
    assert_eq!(
        ask(
            Reference::Prompt("review"),
            focus,
            &[language],
            &Limits {
                max_context_bytes: 2,
                ..Default::default()
            },
        ),
        Err(Error::InvalidContext),
    );
    assert_eq!(
        ask(
            Reference::Prompt("review"),
            focus,
            &[language],
            &Limits {
                max_context_arguments: 0,
                ..Default::default()
            },
        ),
        Err(Error::InvalidContext),
    );
    assert_eq!(
        ask(
            Reference::Prompt("review"),
            focus,
            &[language, language],
            &Limits::default(),
        ),
        Err(Error::InvalidContext),
        "the same argument cannot be filled in twice",
    );
}

#[test]
fn a_rendered_request_is_json_a_server_can_read_back() {
    let request = build_request(
        9,
        Protocol::Modern,
        Reference::Prompt("re\"view"),
        Argument {
            name: "fo\ncus",
            value: "se\\c",
        },
        &[Argument {
            name: "la\"ng",
            value: "ru\tst",
        }],
        &Limits::default(),
        METADATA,
    )
    .expect("quoting is the encoder's job, not the caller's");
    let parsed: Value = serde_json::from_str(&request).expect("the request is JSON");
    let params = parsed.get("params").expect("a request carries params");
    assert_eq!(params["ref"]["name"], Value::from("re\"view"));
    assert_eq!(params["argument"]["name"], Value::from("fo\ncus"));
    assert_eq!(params["argument"]["value"], Value::from("se\\c"));
    assert_eq!(params["context"]["arguments"]["la\"ng"], Value::from("ru\tst"));
}
