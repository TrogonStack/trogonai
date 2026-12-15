//! FreeHand opening context through a real session: first-user placement
//! once, including after a persisted resume.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use tempfile::TempDir;
use trogonai_harness_acp::jsonrpc::{AsyncByteSource, FrameSink};
use trogonai_harness_cli::entry::embedded::Transport;
use trogonai_harness_cli::entry::{AcpStandardStreams, EntryDeps, Machine, ProfileSeams};
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_freehand::{Launch, freehand, freehand_instructions, launch};
use trogonai_harness_gateway::BASE_URL_ENV;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host_native::{SystemEntropy, open_profile_parent};
use trogonai_harness_session::title_generation::INSTRUCTIONS_TEXT as TITLE_INSTRUCTIONS;
use trogonai_harness_style::{
    InstructionGrant, InstructionTrust, Opening, OpeningFacts, OpeningKind, SkillCollision, StyleSession,
};
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::{FinishReason, Message, ModelId, Profile, ProviderUsage, SessionId};

const UNREACHABLE_GATEWAY: &str = "http://127.0.0.1:9";
const AGENTS_GUIDANCE: &str = "Run the tests before you finish.\n";
const STACK_BYTES: usize = 64 * 1024 * 1024;
const TITLE: &str = "Scripted title";

enum Step {
    Answer(&'static str),
}

#[derive(Default)]
struct Scripted {
    steps: Mutex<VecDeque<Step>>,
    seen: Mutex<Vec<ProviderRequest>>,
}

impl Scripted {
    fn new(steps: impl IntoIterator<Item = Step>) -> Arc<Self> {
        Arc::new(Self {
            steps: Mutex::new(steps.into_iter().collect()),
            ..Self::default()
        })
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Vec<ProviderRequest>> {
        self.seen.lock().unwrap()
    }
}

fn answer(text: &str) -> Vec<Result<StreamEvent, ProviderError>> {
    vec![
        Ok(StreamEvent::Content(text.to_owned())),
        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            content: Some(text.to_owned()),
            usage: ProviderUsage {
                input_tokens: Some(1_200),
                output_tokens: Some(30),
                ..ProviderUsage::default()
            },
            finish_reason: Some(FinishReason::Stop),
            ..ProviderCompletion::default()
        }))),
    ]
}

fn is_title_call(request: &ProviderRequest) -> bool {
    matches!(request.messages.first(), Some(Message::System { content }) if content == TITLE_INSTRUCTIONS)
}

#[async_trait]
impl StreamProvider for Scripted {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        if is_title_call(&request) {
            return Ok(Box::pin(futures_util::stream::iter(answer(TITLE))));
        }
        self.seen.lock().unwrap().push(request);
        let Some(Step::Answer(text)) = self.steps.lock().unwrap().pop_front() else {
            return Err(ProviderError::Malformed("a request beyond the script".to_owned()));
        };
        Ok(Box::pin(futures_util::stream::iter(answer(text))))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

struct NoStreams;
struct NoPeer;

impl FrameSink for NoPeer {
    fn send(&mut self, _frame: &str) -> Result<(), String> {
        Ok(())
    }
}

impl AcpStandardStreams for NoStreams {
    fn acp_reader(&self) -> Result<Box<dyn AsyncByteSource>, String> {
        Err("FreeHand reads no standard input".to_owned())
    }

    fn acp_writer(&self) -> Box<dyn FrameSink> {
        Box::new(NoPeer)
    }
}

struct Rig {
    _root: TempDir,
    work: PathBuf,
    deps: EntryDeps,
}

fn rig(guidance: &[(&str, &str)]) -> Rig {
    let root = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(root.path()).unwrap();
    let home = base.join("home");
    let work = base.join("work");
    std::fs::create_dir_all(&work).unwrap();
    for (name, content) in guidance {
        std::fs::write(work.join(name), content).unwrap();
    }
    let machine = Machine::over(
        Arc::new(MapEnvironment::new().with(BASE_URL_ENV, UNREACHABLE_GATEWAY)),
        work.clone(),
        SystemEntropy::open().unwrap(),
        Arc::new(NoStreams),
    );
    let handle = open_profile_parent(&Profile::in_home(&home), Some(&home), true)
        .unwrap()
        .unwrap();
    let profile = ProfileSeams::over(&machine, handle, home);
    Rig {
        _root: root,
        work,
        deps: EntryDeps::over(machine, profile),
    }
}

fn on_big_stack(body: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(body)
        .unwrap()
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

fn first_user(request: &ProviderRequest) -> &str {
    request
        .messages
        .iter()
        .find_map(|message| match message {
            Message::User { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .expect("every request carries a prompt")
}

fn last_user(request: &ProviderRequest) -> &str {
    request
        .messages
        .iter()
        .rev()
        .find_map(|message| match message {
            Message::User { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .expect("every request carries a prompt")
}

fn opening_for(cwd: &Path) -> Opening<'_> {
    Opening {
        kind: OpeningKind::FirstUser,
        collision: SkillCollision::LaterWins,
        max_instruction_chars: Some(40_000),
        facts: OpeningFacts {
            cwd,
            date: Some("2026-12-13"),
            os: Some("macos"),
            arch: Some("aarch64"),
            shell: Some("zsh"),
            git_root: Some(cwd),
            model: None,
            tools: &["bash"],
            docs: None,
            integrations: &[],
            include_environment: true,
        },
        skill_roots: &[],
        replace_candidates: &[],
        append_candidates: &[],
    }
}

fn trusted(workspace: &Path) -> trogonai_harness_style::InstructionDiscovery<'_> {
    let mut discovery = freehand_instructions(workspace);
    discovery.trust = InstructionTrust::Trusted;
    discovery.grant = InstructionGrant::only(workspace);
    discovery
}

fn open_with_opening(rig: &Rig, composed: Launch) -> StyleSession<Transport> {
    let opening = rig
        .deps
        .open_embedded_session(composed.cfg, composed.credential)
        .unwrap();
    block_on(async {
        let runtime = opening.await.unwrap();
        let discovery = trusted(&composed.workspace);
        let opening = opening_for(&composed.workspace);
        StyleSession::start_with_opening(
            &freehand(),
            runtime,
            rig.deps.machine.files.clone(),
            &discovery,
            &opening,
        )
        .await
        .unwrap()
    })
}

fn resume_with_opening(rig: &Rig, composed: Launch, id: &SessionId) -> StyleSession<Transport> {
    let loading = rig
        .deps
        .reopen_embedded_session(composed.cfg, composed.credential, id)
        .unwrap();
    block_on(async {
        let runtime = loading.await.unwrap();
        let discovery = trusted(&composed.workspace);
        let opening = opening_for(&composed.workspace);
        StyleSession::resume_with_opening(
            &freehand(),
            runtime,
            rig.deps.machine.files.clone(),
            &discovery,
            &opening,
        )
        .await
        .unwrap()
    })
}

#[test]
fn a_freehand_opening_names_cwd_on_the_first_user_message_only() {
    on_big_stack(|| {
        let rig = rig(&[("AGENTS.md", AGENTS_GUIDANCE)]);
        let provider = Scripted::new([Step::Answer("done one"), Step::Answer("done two")]);
        let mut composed = launch(&rig.deps).unwrap();
        composed.cfg = composed.cfg.with_stream_provider(provider.clone());
        let session = open_with_opening(&rig, composed);
        block_on(session.prompt("first task")).unwrap();
        block_on(session.prompt("second task")).unwrap();
        session.close();

        let seen = provider.seen();
        let first = first_user(&seen[0]);
        let second = last_user(&seen[1]);
        assert!(first.contains("<context>"), "{first}");
        assert!(first.contains(&format!("cwd: {}", rig.work.display())), "{first}");
        assert!(first.contains("Run the tests before you finish."), "{first}");
        assert!(first.ends_with("first task"), "{first}");
        assert_eq!(second, "second task");
        assert!(!second.contains("<context>"), "{second}");
    });
}

#[test]
fn a_resumed_freehand_session_does_not_repeat_the_first_user_opening() {
    on_big_stack(|| {
        let rig = rig(&[("AGENTS.md", AGENTS_GUIDANCE)]);
        let provider = Scripted::new([Step::Answer("done one"), Step::Answer("done two")]);
        let mut composed = launch(&rig.deps).unwrap();
        composed.cfg = composed.cfg.with_stream_provider(provider.clone());
        let session = open_with_opening(&rig, composed);
        let id = session.id().clone();
        block_on(session.prompt("first task")).unwrap();
        session.close();

        let mut composed = launch(&rig.deps).unwrap();
        composed.cfg = composed.cfg.with_stream_provider(provider.clone());
        let session = resume_with_opening(&rig, composed, &id);
        block_on(session.prompt("second task")).unwrap();
        session.close();

        let seen = provider.seen();
        let resumed = last_user(&seen[1]);
        assert_eq!(resumed, "second task");
        assert!(!resumed.contains("<context>"), "{resumed}");
        assert!(first_user(&seen[0]).contains("<context>"));
    });
}

#[test]
fn a_host_supplies_the_repository_boundary_and_honors_the_project_trust_decision() {
    use trogonai_harness_freehand::open_with_host;
    use trogonai_harness_style::OpeningHost;

    on_big_stack(|| {
        let rig = rig(&[("CLAUDE.md", "Nested guidance")]);
        let root = rig.work.parent().unwrap();
        let agent = tempfile::tempdir().unwrap();
        let agent = agent.path().canonicalize().unwrap();
        std::fs::write(agent.join("AGENTS.md"), "Personal guidance").unwrap();
        std::fs::write(root.join("AGENTS.md"), "Repository guidance").unwrap();
        let mut host = OpeningHost {
            grant: InstructionGrant::of([agent.clone(), root.to_owned()]),
            project_root: Some(root.to_owned()),
            agent_dir: Some(agent),
            os: Some("Linux 6.12".to_owned()),
            arch: Some("aarch64".to_owned()),
            date: Some("2026-01-02".to_owned()),
            ..OpeningHost::workspace_only(&rig.work)
        };
        for trust in [InstructionTrust::Untrusted, InstructionTrust::Trusted] {
            host.trust = trust;
            let provider = Scripted::new([Step::Answer("ok")]);
            let mut composed = launch(&rig.deps).unwrap();
            composed.cfg = composed.cfg.with_stream_provider(provider.clone());
            let session = open_with_host(&rig.deps, composed, None, &host, &freehand()).unwrap();
            block_on(session.prompt("  First task  ")).unwrap();
            session.close();
            let seen = provider.seen();
            let first = first_user(&seen[0]);
            assert!(first.contains("os: Linux 6.12 (aarch64)"));
            assert!(first.contains("date: 2026-01-02"));
            assert!(first.contains(&format!("git repository: {}\n", root.display())));
            assert!(first.contains("Personal guidance"));
            assert_eq!(
                first.contains("Repository guidance"),
                trust == InstructionTrust::Trusted
            );
            assert_eq!(first.contains("Nested guidance"), trust == InstructionTrust::Trusted);
            assert!(first.ends_with("</context>\n\nFirst task\n"));
        }
    });
}
