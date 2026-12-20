use super::{AcpStream, StreamAssignment, client_ops, commands, global, responses, subscriptions};
use crate::acp_prefix::AcpPrefix;
use crate::ext_method_name::ExtMethodName;
use crate::nats::{ClientMethod, GlobalAgentMethod, SessionAgentMethod};
use crate::session_id::AcpSessionId;
use async_nats::subject::ToSubject;

fn p(s: &str) -> AcpPrefix {
    AcpPrefix::new(s).expect("test prefix")
}

fn sid(s: &str) -> AcpSessionId {
    AcpSessionId::new(s).expect("test session id")
}

fn method(s: &str) -> ExtMethodName {
    ExtMethodName::new(s).expect("test method name")
}

#[test]
fn agent_initialize() {
    assert_eq!(
        global::InitializeSubject::new(&p("acp")).to_string(),
        "acp.v1.global.agent.initialize"
    );
}

#[test]
fn agent_authenticate() {
    assert_eq!(
        global::AuthenticateSubject::new(&p("acp")).to_string(),
        "acp.v1.global.agent.authenticate"
    );
}

#[test]
fn agent_logout() {
    assert_eq!(
        global::LogoutSubject::new(&p("acp")).to_string(),
        "acp.v1.global.agent.logout"
    );
}

#[test]
fn agent_session_new() {
    assert_eq!(
        global::SessionNewSubject::new(&p("acp")).to_string(),
        "acp.v1.global.agent.session.new"
    );
}

#[test]
fn agent_session_list() {
    assert_eq!(
        global::SessionListSubject::new(&p("acp")).to_string(),
        "acp.v1.global.agent.session.list"
    );
}

#[test]
fn agent_session_options() {
    assert_eq!(
        global::SessionOptionsSubject::new(&p("acp")).to_string(),
        "acp.v1.global.agent.session.options"
    );
}

#[test]
fn agent_providers_list() {
    assert_eq!(
        global::ProvidersListSubject::new(&p("acp")).to_string(),
        "acp.v1.global.agent.providers.list"
    );
}

#[test]
fn agent_providers_set() {
    assert_eq!(
        global::ProvidersSetSubject::new(&p("acp")).to_string(),
        "acp.v1.global.agent.providers.set"
    );
}

#[test]
fn agent_providers_disable() {
    assert_eq!(
        global::ProvidersDisableSubject::new(&p("acp")).to_string(),
        "acp.v1.global.agent.providers.disable"
    );
}

#[test]
fn agent_ext() {
    assert_eq!(
        global::ExtSubject::new(&p("acp"), &method("my_tool")).to_string(),
        "acp.v1.global.agent.ext._my_tool"
    );
}

#[test]
fn agent_ext_dotted() {
    assert_eq!(
        global::ExtSubject::new(&p("acp"), &method("vendor.op")).to_string(),
        "acp.v1.global.agent.ext._vendor.op"
    );
}

#[test]
fn agent_wildcard_all() {
    assert_eq!(
        subscriptions::GlobalAllSubject::new(&p("acp")).to_string(),
        "acp.v1.global.agent.>"
    );
}

#[test]
fn session_agent_load() {
    assert_eq!(
        commands::LoadSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.agent.load"
    );
}

#[test]
fn session_agent_prompt() {
    assert_eq!(
        commands::PromptSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.agent.prompt"
    );
}

#[test]
fn session_agent_prompt_wildcard() {
    assert_eq!(
        subscriptions::PromptWildcardSubject::new(&p("acp")).to_string(),
        "acp.v1.session.*.agent.prompt"
    );
}

#[test]
fn session_agent_cancel() {
    assert_eq!(
        commands::CancelSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.agent.cancel"
    );
}

#[test]
fn session_agent_cancelled() {
    assert_eq!(
        responses::CancelledSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.agent.cancelled"
    );
}

#[test]
fn session_agent_set_mode() {
    assert_eq!(
        commands::SetModeSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.agent.set_mode"
    );
}

#[test]
fn session_agent_set_config_option() {
    assert_eq!(
        commands::SetConfigOptionSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.agent.set_config_option"
    );
}

#[test]
fn session_agent_fork() {
    assert_eq!(
        commands::ForkSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.agent.fork"
    );
}

#[test]
fn session_agent_resume() {
    assert_eq!(
        commands::ResumeSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.agent.resume"
    );
}

#[test]
fn session_agent_close() {
    assert_eq!(
        commands::CloseSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.agent.close"
    );
}

#[test]
fn session_agent_delete() {
    assert_eq!(
        commands::DeleteSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.agent.delete"
    );
}

#[test]
fn session_agent_ext_ready() {
    assert_eq!(
        responses::ExtReadySubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.agent.ext.ready"
    );
}

#[test]
fn session_agent_response() {
    assert_eq!(
        responses::ResponseSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.agent.response"
    );
}

#[test]
fn session_client_fs_read() {
    assert_eq!(
        client_ops::FsReadTextFileSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.client.fs.read_text_file"
    );
}

#[test]
fn session_client_fs_write() {
    assert_eq!(
        client_ops::FsWriteTextFileSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.client.fs.write_text_file"
    );
}

#[test]
fn session_client_request_permission() {
    assert_eq!(
        client_ops::SessionRequestPermissionSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.client.session.request_permission"
    );
}

#[test]
fn session_client_session_update() {
    assert_eq!(
        client_ops::SessionUpdateSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.client.session.update"
    );
}

#[test]
fn session_client_elicitation_create() {
    assert_eq!(
        client_ops::ElicitationCreateSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.client.elicitation.create"
    );
}

#[test]
fn session_client_elicitation_complete() {
    assert_eq!(
        client_ops::ElicitationCompleteSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.client.elicitation.complete"
    );
}

#[test]
fn session_client_terminal_create() {
    assert_eq!(
        client_ops::TerminalCreateSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.client.terminal.create"
    );
}

#[test]
fn session_client_terminal_kill() {
    assert_eq!(
        client_ops::TerminalKillSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.client.terminal.kill"
    );
}

#[test]
fn session_client_terminal_output() {
    assert_eq!(
        client_ops::TerminalOutputSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.client.terminal.output"
    );
}

#[test]
fn session_client_terminal_release() {
    assert_eq!(
        client_ops::TerminalReleaseSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.client.terminal.release"
    );
}

#[test]
fn session_client_terminal_wait_for_exit() {
    assert_eq!(
        client_ops::TerminalWaitForExitSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.client.terminal.wait_for_exit"
    );
}

#[test]
fn session_wildcard_all() {
    assert_eq!(
        subscriptions::AllSessionSubject::new(&p("acp")).to_string(),
        "acp.v1.session.>"
    );
}

#[test]
fn session_wildcard_one() {
    assert_eq!(
        subscriptions::OneSessionSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.>"
    );
}

#[test]
fn session_wildcard_all_agent() {
    assert_eq!(
        subscriptions::AllAgentSubject::new(&p("acp")).to_string(),
        "acp.v1.session.*.agent.>"
    );
}

#[test]
fn session_wildcard_all_client() {
    assert_eq!(
        subscriptions::AllClientSubject::new(&p("acp")).to_string(),
        "acp.v1.session.*.client.>"
    );
}

#[test]
fn session_wildcard_one_agent() {
    assert_eq!(
        subscriptions::OneAgentSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.agent.>"
    );
}

#[test]
fn session_wildcard_one_client() {
    assert_eq!(
        subscriptions::OneClientSubject::new(&p("acp"), &sid("s1")).to_string(),
        "acp.v1.session.s1.client.>"
    );
}

#[test]
fn custom_prefix_global() {
    assert_eq!(
        global::InitializeSubject::new(&p("myapp")).to_string(),
        "myapp.v1.global.agent.initialize"
    );
    assert_eq!(
        global::SessionNewSubject::new(&p("myapp")).to_string(),
        "myapp.v1.global.agent.session.new"
    );
}

#[test]
fn custom_prefix_session() {
    assert_eq!(
        commands::PromptSubject::new(&p("myapp"), &sid("s1")).to_string(),
        "myapp.v1.session.s1.agent.prompt"
    );
    assert_eq!(
        client_ops::FsReadTextFileSubject::new(&p("myapp"), &sid("s1")).to_string(),
        "myapp.v1.session.s1.client.fs.read_text_file"
    );
}

#[test]
fn new_session_commands_convert_to_nats_subjects() {
    let prefix = p("acp");
    let session = sid("s1");

    assert_eq!(
        commands::ArchiveSubject::new(&prefix, &session)
            .to_subject()
            .to_string(),
        "acp.v1.session.s1.agent.archive"
    );
    assert_eq!(
        commands::SetTitleSubject::new(&prefix, &session)
            .to_subject()
            .to_string(),
        "acp.v1.session.s1.agent.set_title"
    );
    assert_eq!(
        commands::StatusSubject::new(&prefix, &session).to_subject().to_string(),
        "acp.v1.session.s1.agent.status"
    );
    assert_eq!(
        commands::UnarchiveSubject::new(&prefix, &session)
            .to_subject()
            .to_string(),
        "acp.v1.session.s1.agent.unarchive"
    );
}

#[test]
fn stream_assignments() {
    assert_eq!(commands::LoadSubject::STREAM, Some(AcpStream::Commands));
    assert_eq!(commands::PromptSubject::STREAM, Some(AcpStream::Commands));
    assert_eq!(commands::CancelSubject::STREAM, Some(AcpStream::Commands));
    assert_eq!(commands::CloseSubject::STREAM, Some(AcpStream::Commands));
    assert_eq!(commands::DeleteSubject::STREAM, Some(AcpStream::Commands));
    assert_eq!(commands::ArchiveSubject::STREAM, Some(AcpStream::Commands));
    assert_eq!(commands::UnarchiveSubject::STREAM, Some(AcpStream::Commands));
    assert_eq!(commands::StatusSubject::STREAM, Some(AcpStream::Commands));
    assert_eq!(commands::SetTitleSubject::STREAM, Some(AcpStream::Commands));
    assert_eq!(global::AuthStatusSubject::STREAM, None);
    assert_eq!(global::QuotaStatusSubject::STREAM, None);
    assert_eq!(commands::ForkSubject::STREAM, Some(AcpStream::Commands));
    assert_eq!(commands::ResumeSubject::STREAM, Some(AcpStream::Commands));
    assert_eq!(commands::SetModeSubject::STREAM, Some(AcpStream::Commands));
    assert_eq!(commands::SetConfigOptionSubject::STREAM, Some(AcpStream::Commands));

    assert_eq!(global::InitializeSubject::STREAM, Some(AcpStream::Global));
    assert_eq!(global::AuthenticateSubject::STREAM, Some(AcpStream::Global));
    assert_eq!(global::LogoutSubject::STREAM, Some(AcpStream::Global));
    assert_eq!(global::SessionNewSubject::STREAM, Some(AcpStream::Global));
    assert_eq!(global::SessionListSubject::STREAM, None);
    assert_eq!(global::SessionOptionsSubject::STREAM, None);
    assert_eq!(global::ProvidersListSubject::STREAM, None);
    assert_eq!(global::ProvidersSetSubject::STREAM, None);
    assert_eq!(global::ProvidersDisableSubject::STREAM, None);
    assert_eq!(global::ExtSubject::STREAM, Some(AcpStream::GlobalExt));
    assert_eq!(global::ExtNotifySubject::STREAM, Some(AcpStream::GlobalExt));

    assert_eq!(responses::CancelledSubject::STREAM, Some(AcpStream::Responses));
    assert_eq!(responses::ExtReadySubject::STREAM, Some(AcpStream::Responses));
    assert_eq!(responses::ResponseSubject::STREAM, Some(AcpStream::Responses));

    // Only the client notifications are stored; the requests (and extension
    // calls, which share a subject with extension notifications) stay core,
    // so no stream answers a request first.
    assert_eq!(client_ops::SessionUpdateSubject::STREAM, Some(AcpStream::ClientOps));
    assert_eq!(
        client_ops::ElicitationCompleteSubject::STREAM,
        Some(AcpStream::ClientOps)
    );
    assert_eq!(client_ops::FsReadTextFileSubject::STREAM, None);
    assert_eq!(client_ops::FsWriteTextFileSubject::STREAM, None);
    assert_eq!(client_ops::SessionRequestPermissionSubject::STREAM, None);
    assert_eq!(client_ops::ElicitationCreateSubject::STREAM, None);
    assert_eq!(client_ops::TerminalCreateSubject::STREAM, None);
    assert_eq!(client_ops::TerminalKillSubject::STREAM, None);
    assert_eq!(client_ops::TerminalOutputSubject::STREAM, None);
    assert_eq!(client_ops::TerminalReleaseSubject::STREAM, None);
    assert_eq!(client_ops::TerminalWaitForExitSubject::STREAM, None);

    assert_eq!(subscriptions::AllAgentSubject::STREAM, None);
    assert_eq!(subscriptions::AllAgentExtSubject::STREAM, None);
    assert_eq!(subscriptions::AllClientSubject::STREAM, None);
    assert_eq!(subscriptions::AllSessionSubject::STREAM, None);
    assert_eq!(subscriptions::GlobalAllSubject::STREAM, None);
    assert_eq!(subscriptions::OneAgentSubject::STREAM, None);
    assert_eq!(subscriptions::OneClientSubject::STREAM, None);
    assert_eq!(subscriptions::OneSessionSubject::STREAM, None);
    assert_eq!(subscriptions::PromptWildcardSubject::STREAM, None);
}

#[test]
fn acp_stream_display() {
    assert_eq!(AcpStream::Commands.to_string(), "COMMANDS");
    assert_eq!(AcpStream::Responses.to_string(), "RESPONSES");
    assert_eq!(AcpStream::ClientOps.to_string(), "CLIENT_OPS");
    assert_eq!(AcpStream::Global.to_string(), "GLOBAL");
    assert_eq!(AcpStream::GlobalExt.to_string(), "GLOBAL_EXT");
}

#[test]
fn no_overlap_agent_and_session_are_distinct() {
    let global = subscriptions::GlobalAllSubject::new(&p("acp"));
    let session_agent = subscriptions::AllAgentSubject::new(&p("acp"));

    assert!(global.to_string().starts_with("acp.v1.global.agent."));
    assert!(session_agent.to_string().starts_with("acp.v1.session."));
}

#[test]
fn session_scoped_agent_subjects_share_layout() {
    let prefix = p("acp");
    let session_id = sid("abc");
    let expected = format!("{}.v1.session.{}.agent.", prefix.as_str(), session_id.as_str());

    assert!(
        commands::LoadSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        commands::PromptSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        commands::CancelSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        commands::SetModeSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        commands::SetConfigOptionSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        commands::ForkSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        commands::ResumeSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        commands::CloseSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        commands::DeleteSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
}

#[test]
fn session_scoped_client_subjects_share_layout() {
    let prefix = p("acp");
    let session_id = sid("abc");
    let expected = format!("{}.v1.session.{}.client.", prefix.as_str(), session_id.as_str());

    assert!(
        client_ops::FsReadTextFileSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        client_ops::FsWriteTextFileSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        client_ops::SessionRequestPermissionSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        client_ops::SessionUpdateSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        client_ops::ElicitationCreateSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        client_ops::ElicitationCompleteSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        client_ops::TerminalCreateSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        client_ops::TerminalKillSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        client_ops::TerminalOutputSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        client_ops::TerminalReleaseSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
    assert!(
        client_ops::TerminalWaitForExitSubject::new(&prefix, &session_id)
            .to_string()
            .starts_with(&expected)
    );
}

#[test]
fn to_subject_produces_correct_nats_subject() {
    let prefix = p("acp");
    let sid = sid("s1");

    assert_eq!(
        commands::LoadSubject::new(&prefix, &sid).to_subject().as_str(),
        "acp.v1.session.s1.agent.load"
    );
    assert_eq!(
        commands::CancelSubject::new(&prefix, &sid).to_subject().as_str(),
        "acp.v1.session.s1.agent.cancel"
    );
    assert_eq!(
        commands::CloseSubject::new(&prefix, &sid).to_subject().as_str(),
        "acp.v1.session.s1.agent.close"
    );
    assert_eq!(
        commands::DeleteSubject::new(&prefix, &sid).to_subject().as_str(),
        "acp.v1.session.s1.agent.delete"
    );
    assert_eq!(
        commands::ForkSubject::new(&prefix, &sid).to_subject().as_str(),
        "acp.v1.session.s1.agent.fork"
    );
    assert_eq!(
        commands::ResumeSubject::new(&prefix, &sid).to_subject().as_str(),
        "acp.v1.session.s1.agent.resume"
    );
    assert_eq!(
        commands::SetModeSubject::new(&prefix, &sid).to_subject().as_str(),
        "acp.v1.session.s1.agent.set_mode"
    );
    assert_eq!(
        commands::SetConfigOptionSubject::new(&prefix, &sid)
            .to_subject()
            .as_str(),
        "acp.v1.session.s1.agent.set_config_option"
    );
    // ExtNotifySubject doesn't impl ToSubject — verify via Display
    assert_eq!(
        global::ExtNotifySubject::new(&prefix, &method("my_tool")).to_string(),
        "acp.v1.global.agent.ext._my_tool"
    );

    // Subscription subjects
    assert_eq!(
        subscriptions::AllSessionSubject::new(&prefix).to_subject().as_str(),
        "acp.v1.session.>"
    );
    assert_eq!(
        subscriptions::OneSessionSubject::new(&prefix, &sid)
            .to_subject()
            .as_str(),
        "acp.v1.session.s1.>"
    );
    assert_eq!(
        subscriptions::OneAgentSubject::new(&prefix, &sid).to_subject().as_str(),
        "acp.v1.session.s1.agent.>"
    );
    assert_eq!(
        subscriptions::OneClientSubject::new(&prefix, &sid)
            .to_subject()
            .as_str(),
        "acp.v1.session.s1.client.>"
    );
    assert_eq!(
        subscriptions::PromptWildcardSubject::new(&prefix).to_subject().as_str(),
        "acp.v1.session.*.agent.prompt"
    );

    // Response subject
    assert_eq!(
        responses::ResponseSubject::new(&prefix, &sid).to_subject().as_str(),
        "acp.v1.session.s1.agent.response"
    );
}

#[test]
fn session_agent_method_subjects_match_the_command_subjects() {
    let (prefix, s) = (p("my.multi.part"), sid("s1"));
    let cases = [
        (
            SessionAgentMethod::Load,
            commands::LoadSubject::new(&prefix, &s).to_string(),
        ),
        (
            SessionAgentMethod::Prompt,
            commands::PromptSubject::new(&prefix, &s).to_string(),
        ),
        (
            SessionAgentMethod::Cancel,
            commands::CancelSubject::new(&prefix, &s).to_string(),
        ),
        (
            SessionAgentMethod::SetMode,
            commands::SetModeSubject::new(&prefix, &s).to_string(),
        ),
        (
            SessionAgentMethod::SetConfigOption,
            commands::SetConfigOptionSubject::new(&prefix, &s).to_string(),
        ),
        (
            SessionAgentMethod::Fork,
            commands::ForkSubject::new(&prefix, &s).to_string(),
        ),
        (
            SessionAgentMethod::Resume,
            commands::ResumeSubject::new(&prefix, &s).to_string(),
        ),
        (
            SessionAgentMethod::Close,
            commands::CloseSubject::new(&prefix, &s).to_string(),
        ),
        (
            SessionAgentMethod::Delete,
            commands::DeleteSubject::new(&prefix, &s).to_string(),
        ),
        (
            SessionAgentMethod::Archive,
            commands::ArchiveSubject::new(&prefix, &s).to_string(),
        ),
        (
            SessionAgentMethod::Unarchive,
            commands::UnarchiveSubject::new(&prefix, &s).to_string(),
        ),
        (
            SessionAgentMethod::Status,
            commands::StatusSubject::new(&prefix, &s).to_string(),
        ),
        (
            SessionAgentMethod::SetTitle,
            commands::SetTitleSubject::new(&prefix, &s).to_string(),
        ),
    ];
    for (method, subject) in cases {
        assert_eq!(method.subject(&prefix, &s), subject, "{method:?}");
    }
}

#[test]
fn global_agent_method_subjects_match_the_global_subjects() {
    let prefix = p("my.multi.part");
    let ext = method("vendor.op");
    let cases = [
        (
            GlobalAgentMethod::Initialize,
            global::InitializeSubject::new(&prefix).to_string(),
        ),
        (
            GlobalAgentMethod::Authenticate,
            global::AuthenticateSubject::new(&prefix).to_string(),
        ),
        (
            GlobalAgentMethod::AuthStatus,
            global::AuthStatusSubject::new(&prefix).to_string(),
        ),
        (
            GlobalAgentMethod::QuotaStatus,
            global::QuotaStatusSubject::new(&prefix).to_string(),
        ),
        (
            GlobalAgentMethod::Logout,
            global::LogoutSubject::new(&prefix).to_string(),
        ),
        (
            GlobalAgentMethod::SessionNew,
            global::SessionNewSubject::new(&prefix).to_string(),
        ),
        (
            GlobalAgentMethod::SessionList,
            global::SessionListSubject::new(&prefix).to_string(),
        ),
        (
            GlobalAgentMethod::SessionOptions,
            global::SessionOptionsSubject::new(&prefix).to_string(),
        ),
        (
            GlobalAgentMethod::ProvidersList,
            global::ProvidersListSubject::new(&prefix).to_string(),
        ),
        (
            GlobalAgentMethod::ProvidersSet,
            global::ProvidersSetSubject::new(&prefix).to_string(),
        ),
        (
            GlobalAgentMethod::ProvidersDisable,
            global::ProvidersDisableSubject::new(&prefix).to_string(),
        ),
        (
            GlobalAgentMethod::Ext(ext.clone()),
            global::ExtSubject::new(&prefix, &ext).to_string(),
        ),
        (
            GlobalAgentMethod::Ext(ext.clone()),
            global::ExtNotifySubject::new(&prefix, &ext).to_string(),
        ),
    ];
    for (method, subject) in cases {
        assert_eq!(method.subject(&prefix), subject, "{method:?}");
    }
}

#[test]
fn client_method_subjects_match_the_client_op_subjects() {
    let (prefix, s) = (p("my.multi.part"), sid("s1"));
    let ext = method("_vendor/op");
    let cases = [
        (
            ClientMethod::FsReadTextFile,
            client_ops::FsReadTextFileSubject::new(&prefix, &s).to_string(),
        ),
        (
            ClientMethod::FsWriteTextFile,
            client_ops::FsWriteTextFileSubject::new(&prefix, &s).to_string(),
        ),
        (
            ClientMethod::SessionRequestPermission,
            client_ops::SessionRequestPermissionSubject::new(&prefix, &s).to_string(),
        ),
        (
            ClientMethod::SessionUpdate,
            client_ops::SessionUpdateSubject::new(&prefix, &s).to_string(),
        ),
        (
            ClientMethod::TerminalCreate,
            client_ops::TerminalCreateSubject::new(&prefix, &s).to_string(),
        ),
        (
            ClientMethod::TerminalKill,
            client_ops::TerminalKillSubject::new(&prefix, &s).to_string(),
        ),
        (
            ClientMethod::TerminalOutput,
            client_ops::TerminalOutputSubject::new(&prefix, &s).to_string(),
        ),
        (
            ClientMethod::TerminalRelease,
            client_ops::TerminalReleaseSubject::new(&prefix, &s).to_string(),
        ),
        (
            ClientMethod::TerminalWaitForExit,
            client_ops::TerminalWaitForExitSubject::new(&prefix, &s).to_string(),
        ),
        (
            ClientMethod::ElicitationCreate,
            client_ops::ElicitationCreateSubject::new(&prefix, &s).to_string(),
        ),
        (
            ClientMethod::ElicitationComplete,
            client_ops::ElicitationCompleteSubject::new(&prefix, &s).to_string(),
        ),
        (
            ClientMethod::Ext(ext.clone()),
            client_ops::ExtSubject::new(&prefix, &s, &ext).to_string(),
        ),
    ];
    for (method, subject) in cases {
        assert_eq!(method.subject(&prefix, &s), subject, "{method:?}");
    }
}
