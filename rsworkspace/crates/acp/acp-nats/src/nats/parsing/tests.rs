use super::*;

fn session(sid: &str, method: SessionAgentMethod) -> ParsedAgentSubject {
    ParsedAgentSubject::Session {
        session_id: AcpSessionId::new(sid).unwrap(),
        method,
    }
}

// Agent global methods

#[test]
fn parse_agent_initialize() {
    assert_eq!(
        parse_agent_subject("acp.v1.global.agent.initialize").unwrap(),
        ParsedAgentSubject::Global(GlobalAgentMethod::Initialize)
    );
}

#[test]
fn parse_agent_authenticate() {
    assert_eq!(
        parse_agent_subject("acp.v1.global.agent.authenticate").unwrap(),
        ParsedAgentSubject::Global(GlobalAgentMethod::Authenticate)
    );
}

#[test]
fn parse_agent_logout() {
    assert_eq!(
        parse_agent_subject("acp.v1.global.agent.logout").unwrap(),
        ParsedAgentSubject::Global(GlobalAgentMethod::Logout)
    );
}

#[test]
fn parse_agent_session_new() {
    assert_eq!(
        parse_agent_subject("acp.v1.global.agent.session.new").unwrap(),
        ParsedAgentSubject::Global(GlobalAgentMethod::SessionNew)
    );
}

#[test]
fn parse_agent_session_list() {
    assert_eq!(
        parse_agent_subject("acp.v1.global.agent.session.list").unwrap(),
        ParsedAgentSubject::Global(GlobalAgentMethod::SessionList)
    );
}

#[test]
fn parse_agent_session_options() {
    assert_eq!(
        parse_agent_subject("acp.v1.global.agent.session.options").unwrap(),
        ParsedAgentSubject::Global(GlobalAgentMethod::SessionOptions)
    );
}

#[test]
fn parse_agent_providers_list() {
    assert_eq!(
        parse_agent_subject("acp.v1.global.agent.providers.list").unwrap(),
        ParsedAgentSubject::Global(GlobalAgentMethod::ProvidersList)
    );
}

#[test]
fn parse_agent_providers_set() {
    assert_eq!(
        parse_agent_subject("acp.v1.global.agent.providers.set").unwrap(),
        ParsedAgentSubject::Global(GlobalAgentMethod::ProvidersSet)
    );
}

#[test]
fn parse_agent_providers_disable() {
    assert_eq!(
        parse_agent_subject("acp.v1.global.agent.providers.disable").unwrap(),
        ParsedAgentSubject::Global(GlobalAgentMethod::ProvidersDisable)
    );
}

#[test]
fn parse_agent_ext() {
    assert_eq!(
        parse_agent_subject("acp.v1.global.agent.ext.my_tool").unwrap(),
        ParsedAgentSubject::Global(GlobalAgentMethod::Ext(ExtMethodName::new("my_tool").unwrap()))
    );
}

#[test]
fn parse_agent_ext_dotted() {
    assert_eq!(
        parse_agent_subject("acp.v1.global.agent.ext.vendor.op").unwrap(),
        ParsedAgentSubject::Global(GlobalAgentMethod::Ext(ExtMethodName::new("vendor.op").unwrap()))
    );
}

#[test]
fn agent_ext_keeps_the_sdk_name_with_slash_and_underscore() {
    let subject = "acp.v1.global.agent.ext._vendor/method";
    let Some(ParsedAgentSubject::Global(method)) = parse_agent_subject(subject) else {
        panic!("{subject} must parse as a global agent ext method");
    };
    assert_eq!(
        method,
        GlobalAgentMethod::Ext(ExtMethodName::new("_vendor/method").unwrap())
    );
    assert_eq!(method.wire_method(), "ext._vendor/method");
    assert_eq!(method.protocol_method(), "_vendor/method");
}

// Session-scoped agent methods

#[test]
fn parse_session_agent_load() {
    assert_eq!(
        parse_agent_subject("acp.v1.session.s1.agent.load").unwrap(),
        session("s1", SessionAgentMethod::Load)
    );
}

#[test]
fn parse_session_agent_prompt() {
    assert_eq!(
        parse_agent_subject("acp.v1.session.s1.agent.prompt").unwrap(),
        session("s1", SessionAgentMethod::Prompt)
    );
}

#[test]
fn parse_session_agent_cancel() {
    assert_eq!(
        parse_agent_subject("acp.v1.session.s1.agent.cancel").unwrap(),
        session("s1", SessionAgentMethod::Cancel)
    );
}

#[test]
fn parse_session_agent_set_mode() {
    assert_eq!(
        parse_agent_subject("acp.v1.session.s1.agent.set_mode").unwrap(),
        session("s1", SessionAgentMethod::SetMode)
    );
}

#[test]
fn parse_session_agent_set_config_option() {
    assert_eq!(
        parse_agent_subject("acp.v1.session.s1.agent.set_config_option").unwrap(),
        session("s1", SessionAgentMethod::SetConfigOption)
    );
}

#[test]
fn parse_session_agent_fork() {
    assert_eq!(
        parse_agent_subject("acp.v1.session.s1.agent.fork").unwrap(),
        session("s1", SessionAgentMethod::Fork)
    );
}

#[test]
fn parse_session_agent_resume() {
    assert_eq!(
        parse_agent_subject("acp.v1.session.s1.agent.resume").unwrap(),
        session("s1", SessionAgentMethod::Resume)
    );
}

#[test]
fn parse_session_agent_close() {
    assert_eq!(
        parse_agent_subject("acp.v1.session.s1.agent.close").unwrap(),
        session("s1", SessionAgentMethod::Close)
    );
}

#[test]
fn parse_session_agent_delete() {
    assert_eq!(
        parse_agent_subject("acp.v1.session.s1.agent.delete").unwrap(),
        session("s1", SessionAgentMethod::Delete)
    );
}

#[test]
fn parse_agent_custom_prefix() {
    assert_eq!(
        parse_agent_subject("myapp.agent.initialize").unwrap(),
        ParsedAgentSubject::Global(GlobalAgentMethod::Initialize)
    );
}

#[test]
fn parse_session_agent_custom_prefix() {
    assert_eq!(
        parse_agent_subject("myapp.session.s1.agent.prompt").unwrap(),
        session("s1", SessionAgentMethod::Prompt)
    );
}

#[test]
fn parse_agent_empty_returns_none() {
    assert!(parse_agent_subject("").is_none());
}

#[test]
fn parse_agent_unknown_method_returns_none() {
    assert!(parse_agent_subject("acp.v1.global.agent.unknown").is_none());
}

#[test]
fn parse_agent_invalid_session_id_returns_none() {
    assert!(parse_agent_subject("acp.v1.session.s*1.agent.load").is_none());
}

#[test]
fn parse_agent_client_subject_returns_none() {
    assert!(parse_agent_subject("acp.v1.session.s1.client.session.update").is_none());
}

#[test]
fn parse_agent_no_overlap_with_session_id_agent() {
    assert_eq!(
        parse_agent_subject("acp.v1.session.agent.agent.load").unwrap(),
        session("agent", SessionAgentMethod::Load)
    );
}

// Client methods

#[test]
fn parse_client_fs_read() {
    let parsed = parse_client_subject("acp.v1.session.s1.client.fs.read_text_file").unwrap();
    assert_eq!(parsed.session_id.as_str(), "s1");
    assert_eq!(parsed.method, ClientMethod::FsReadTextFile);
}

#[test]
fn parse_client_fs_write() {
    let parsed = parse_client_subject("acp.v1.session.s1.client.fs.write_text_file").unwrap();
    assert_eq!(parsed.session_id.as_str(), "s1");
    assert_eq!(parsed.method, ClientMethod::FsWriteTextFile);
}

#[test]
fn parse_client_request_permission() {
    let parsed = parse_client_subject("acp.v1.session.s1.client.session.request_permission").unwrap();
    assert_eq!(parsed.session_id.as_str(), "s1");
    assert_eq!(parsed.method, ClientMethod::SessionRequestPermission);
}

#[test]
fn parse_client_session_update() {
    let parsed = parse_client_subject("acp.v1.session.s1.client.session.update").unwrap();
    assert_eq!(parsed.session_id.as_str(), "s1");
    assert_eq!(parsed.method, ClientMethod::SessionUpdate);
}

#[test]
fn parse_client_terminal_create() {
    let parsed = parse_client_subject("acp.v1.session.s1.client.terminal.create").unwrap();
    assert_eq!(parsed.session_id.as_str(), "s1");
    assert_eq!(parsed.method, ClientMethod::TerminalCreate);
}

#[test]
fn parse_client_terminal_kill() {
    let parsed = parse_client_subject("acp.v1.session.s1.client.terminal.kill").unwrap();
    assert_eq!(parsed.session_id.as_str(), "s1");
    assert_eq!(parsed.method, ClientMethod::TerminalKill);
}

#[test]
fn parse_client_terminal_output() {
    let parsed = parse_client_subject("acp.v1.session.s1.client.terminal.output").unwrap();
    assert_eq!(parsed.session_id.as_str(), "s1");
    assert_eq!(parsed.method, ClientMethod::TerminalOutput);
}

#[test]
fn parse_client_terminal_release() {
    let parsed = parse_client_subject("acp.v1.session.s1.client.terminal.release").unwrap();
    assert_eq!(parsed.session_id.as_str(), "s1");
    assert_eq!(parsed.method, ClientMethod::TerminalRelease);
}

#[test]
fn parse_client_terminal_wait() {
    let parsed = parse_client_subject("acp.v1.session.s1.client.terminal.wait_for_exit").unwrap();
    assert_eq!(parsed.session_id.as_str(), "s1");
    assert_eq!(parsed.method, ClientMethod::TerminalWaitForExit);
}

#[test]
fn parse_client_elicitation_create() {
    let parsed = parse_client_subject("acp.v1.session.s1.client.elicitation.create").unwrap();
    assert_eq!(parsed.session_id.as_str(), "s1");
    assert_eq!(parsed.method, ClientMethod::ElicitationCreate);
}

#[test]
fn parse_client_elicitation_complete() {
    let parsed = parse_client_subject("acp.v1.session.s1.client.elicitation.complete").unwrap();
    assert_eq!(parsed.session_id.as_str(), "s1");
    assert_eq!(parsed.method, ClientMethod::ElicitationComplete);
}

#[test]
fn parse_client_ext_prompt_response_is_a_generic_extension() {
    // `ext/session/prompt_response` was a bridge extension with a dedicated
    // variant and handler, both removed once the prompt path moved to a
    // JetStream response consumer. It now takes the generic `ext.` route, so a
    // publisher that still sends it reaches the client's ext handler rather
    // than a decode-and-drop.
    let parsed = parse_client_subject("acp.v1.session.s1.client.ext.session.prompt_response").unwrap();
    assert_eq!(parsed.session_id.as_str(), "s1");
    assert_eq!(
        parsed.method,
        ClientMethod::Ext(ExtMethodName::new("session.prompt_response").unwrap())
    );
}

#[test]
fn parse_client_custom_prefix() {
    let parsed = parse_client_subject("myapp.session.s1.client.fs.read_text_file").unwrap();
    assert_eq!(parsed.session_id.as_str(), "s1");
    assert_eq!(parsed.method, ClientMethod::FsReadTextFile);
}

#[test]
fn parse_client_empty_returns_none() {
    assert!(parse_client_subject("").is_none());
}

#[test]
fn parse_client_no_session_returns_none() {
    assert!(parse_client_subject("acp.client.fs.read_text_file").is_none());
}

#[test]
fn parse_client_unknown_method_returns_none() {
    assert!(parse_client_subject("acp.v1.session.s1.client.unknown").is_none());
}

#[test]
fn parse_client_session_but_no_valid_method_returns_none() {
    assert!(parse_client_subject("acp.v1.session.s1.client.nope").is_none());
}

#[test]
fn parse_client_prefix_containing_session_word() {
    let parsed = parse_client_subject("my.session.app.session.s1.client.fs.read_text_file").unwrap();
    assert_eq!(parsed.session_id.as_str(), "s1");
    assert_eq!(parsed.method, ClientMethod::FsReadTextFile);
}

#[test]
fn parse_session_agent_unknown_method_returns_none() {
    assert!(parse_agent_subject("acp.v1.session.s1.agent.unknown").is_none());
}

#[test]
fn parse_agent_prefix_containing_agent_word() {
    assert_eq!(
        parse_agent_subject("org.agent.app.agent.initialize").unwrap(),
        ParsedAgentSubject::Global(GlobalAgentMethod::Initialize)
    );
}

#[test]
fn parse_session_agent_prefix_containing_session_word() {
    assert_eq!(
        parse_agent_subject("my.session.app.session.s1.agent.prompt").unwrap(),
        session("s1", SessionAgentMethod::Prompt)
    );
}

#[test]
fn parse_agent_prefix_containing_session_falls_through_to_global() {
    assert_eq!(
        parse_agent_subject("my.session.handler.agent.initialize").unwrap(),
        ParsedAgentSubject::Global(GlobalAgentMethod::Initialize)
    );
}

#[test]
fn parse_client_ext_method() {
    let parsed = parse_client_subject("acp.v1.session.s1.client.ext.my_tool").unwrap();
    assert_eq!(parsed.session_id.as_str(), "s1");
    assert_eq!(parsed.method, ClientMethod::Ext(ExtMethodName::new("my_tool").unwrap()));
}

#[test]
fn client_ext_keeps_the_sdk_name_with_slash_and_underscore() {
    let parsed = parse_client_subject("acp.v1.session.s1.client.ext._vendor/method").unwrap();
    assert_eq!(
        parsed.method,
        ClientMethod::Ext(ExtMethodName::new("_vendor/method").unwrap())
    );
    assert_eq!(parsed.method.protocol_method(), "_vendor/method");
}

#[test]
fn global_agent_methods_round_trip_through_subject_terminal() {
    let methods = [
        GlobalAgentMethod::Initialize,
        GlobalAgentMethod::Authenticate,
        GlobalAgentMethod::Logout,
        GlobalAgentMethod::SessionNew,
        GlobalAgentMethod::SessionList,
        GlobalAgentMethod::SessionOptions,
        GlobalAgentMethod::ProvidersList,
        GlobalAgentMethod::ProvidersSet,
        GlobalAgentMethod::ProvidersDisable,
    ];
    for method in methods {
        let subject = format!("acp.v1.global.agent.{}", method.wire_method());
        let parsed = parse_agent_subject(&subject);
        assert_eq!(parsed, Some(ParsedAgentSubject::Global(method.clone())));
    }
}

#[test]
fn global_agent_protocol_methods_match_acp_vocabulary() {
    assert_eq!(GlobalAgentMethod::SessionNew.protocol_method(), "session/new");
    assert_eq!(GlobalAgentMethod::SessionList.protocol_method(), "session/list");
    assert_eq!(GlobalAgentMethod::SessionOptions.protocol_method(), "session/options");
    assert_eq!(GlobalAgentMethod::ProvidersList.protocol_method(), "providers/list");
    assert_eq!(GlobalAgentMethod::ProvidersSet.protocol_method(), "providers/set");
    assert_eq!(
        GlobalAgentMethod::ProvidersDisable.protocol_method(),
        "providers/disable"
    );
    assert_eq!(GlobalAgentMethod::Initialize.protocol_method(), "initialize");
    assert_eq!(GlobalAgentMethod::Authenticate.protocol_method(), "authenticate");
    assert_eq!(GlobalAgentMethod::Logout.protocol_method(), "logout");
    let ext = GlobalAgentMethod::Ext(crate::ext_method_name::ExtMethodName::new("custom").unwrap());
    assert_eq!(ext.wire_method(), "ext._custom");
    assert_eq!(ext.protocol_method(), "_custom");
}

#[test]
fn session_agent_methods_round_trip_through_subject_terminal() {
    let methods = [
        SessionAgentMethod::Load,
        SessionAgentMethod::Prompt,
        SessionAgentMethod::Cancel,
        SessionAgentMethod::SetMode,
        SessionAgentMethod::SetConfigOption,
        SessionAgentMethod::Fork,
        SessionAgentMethod::Resume,
        SessionAgentMethod::Close,
        SessionAgentMethod::Delete,
    ];
    for method in methods {
        let subject = format!("acp.v1.session.s1.agent.{}", method.wire_method());
        let parsed = parse_agent_subject(&subject);
        match parsed {
            Some(ParsedAgentSubject::Session { session_id, method: m }) => {
                assert_eq!(session_id.as_str(), "s1");
                assert_eq!(m, method);
                assert_eq!(m.protocol_method(), format!("session/{}", method.wire_method()));
            }
            other => panic!("expected session subject for {subject}, got {other:?}"),
        }
    }
}

#[test]
fn client_methods_round_trip_through_subject_suffix() {
    let methods = [
        ClientMethod::FsReadTextFile,
        ClientMethod::FsWriteTextFile,
        ClientMethod::SessionRequestPermission,
        ClientMethod::SessionUpdate,
        ClientMethod::TerminalCreate,
        ClientMethod::TerminalKill,
        ClientMethod::TerminalOutput,
        ClientMethod::TerminalRelease,
        ClientMethod::TerminalWaitForExit,
        ClientMethod::ElicitationCreate,
        ClientMethod::ElicitationComplete,
    ];
    for method in methods {
        let suffix = method.protocol_method().replace('/', ".");
        let parsed = ClientMethod::from_subject_suffix(&suffix);
        assert_eq!(parsed, Some(method));
    }
}

#[test]
fn client_ext_method_maps_protocol_to_subject_terminal() {
    let method = ClientMethod::Ext(ExtMethodName::new("custom").unwrap());
    assert_eq!(method.protocol_method(), "_custom");
    assert_eq!(ClientMethod::from_subject_suffix("ext.custom"), Some(method));
}

#[test]
fn parse_client_subject_rejects_agent_subjects() {
    assert!(parse_client_subject("acp.v1.session.s1.agent.prompt").is_none());
}

#[test]
fn client_notifications_are_the_methods_that_expect_no_answer() {
    assert!(ClientMethod::SessionUpdate.is_notification(false));
    assert!(ClientMethod::ElicitationComplete.is_notification(false));
    assert!(ClientMethod::Ext(ExtMethodName::new("my_tool").unwrap()).is_notification(false));
    assert!(!ClientMethod::Ext(ExtMethodName::new("my_tool").unwrap()).is_notification(true));
    assert!(!ClientMethod::SessionRequestPermission.is_notification(false));
    assert!(!ClientMethod::FsReadTextFile.is_notification(true));
}
