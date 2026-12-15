//! Pi opening context through a real session: system sections, cwd and
//! granted guidance without the ordinary harness prompt shape.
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
use trogonai_harness_gateway::BASE_URL_ENV;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host_native::{SystemEntropy, open_profile_parent};
use trogonai_harness_pi::{PI_SYSTEM_PROMPT, launch, pi, pi_instructions, pi_opening};
use trogonai_harness_session::title_generation::INSTRUCTIONS_TEXT as TITLE_INSTRUCTIONS;
use trogonai_harness_style::{InstructionGrant, InstructionTrust, Opening, OpeningModel, StyleSession};
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::{FinishReason, Message, ModelId, Profile, ProviderUsage};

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
        Err("Pi reads no standard input".to_owned())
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

fn systems(request: &ProviderRequest) -> Vec<&str> {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::System { content } => Some(content.as_str()),
            _ => None,
        })
        .collect()
}

fn users(request: &ProviderRequest) -> Vec<&str> {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::User { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect()
}

fn opening_for(cwd: &Path) -> Opening<'_> {
    let mut opening = pi_opening(cwd, &[], &[], &[]);
    opening.facts.date = Some("2026-12-13");
    opening.facts.os = Some("macos");
    opening.facts.model = Some(OpeningModel {
        id: "synthetic-reasoner",
        name: "Reasoner",
        provider: "offline",
    });
    opening
}

fn trusted(workspace: &Path) -> trogonai_harness_style::InstructionDiscovery<'_> {
    let mut discovery = pi_instructions(workspace);
    discovery.trust = InstructionTrust::Trusted;
    discovery.grant = InstructionGrant::only(workspace);
    discovery
}

fn open_with_opening(rig: &Rig, composed: trogonai_harness_pi::Launch) -> StyleSession<Transport> {
    let opening = rig
        .deps
        .open_embedded_session(composed.cfg, composed.credential)
        .unwrap();
    block_on(async {
        let runtime = opening.await.unwrap();
        let discovery = trusted(&composed.workspace);
        let opening = opening_for(&composed.workspace);
        StyleSession::start_with_opening(&pi(), runtime, rig.deps.machine.files.clone(), &discovery, &opening)
            .await
            .unwrap()
    })
}

#[test]
fn a_pi_opening_emits_system_sections_and_names_cwd() {
    on_big_stack(|| {
        let rig = rig(&[("AGENTS.md", AGENTS_GUIDANCE)]);
        let provider = Scripted::new([Step::Answer("ok")]);
        let mut composed = launch(&rig.deps).unwrap();
        composed.cfg = composed.cfg.with_stream_provider(provider.clone());
        let session = open_with_opening(&rig, composed);
        block_on(session.prompt("hello")).unwrap();
        session.close();

        let seen = provider.seen();
        let system = systems(&seen[0]).join("\n");
        assert!(system.starts_with(PI_SYSTEM_PROMPT), "{system}");
        assert!(system.contains("<tools>"), "{system}");
        assert!(system.contains("<rules>"), "{system}");
        assert!(system.contains("<project_context>"), "{system}");
        assert!(system.contains("<model>"), "{system}");
        assert!(system.contains("<cwd>"), "{system}");
        assert!(system.contains(&rig.work.display().to_string()), "{system}");
        assert!(system.contains("Run the tests before you finish."), "{system}");
        assert!(!system.contains("2026-12-13"), "{system}");
        assert!(!system.contains("macos"), "{system}");
        assert!(!system.contains("<preamble>"), "{system}");
        assert!(
            system.contains("Reasoner (id: synthetic-reasoner, provider: offline)."),
            "{system}"
        );
        assert_eq!(users(&seen[0]), ["hello"]);
    });
}

#[test]
fn granted_agent_files_and_documentation_are_part_of_the_pi_opening() {
    use trogonai_harness_pi::open_with_host;
    use trogonai_harness_style::OpeningHost;

    on_big_stack(|| {
        let rig = rig(&[("AGENTS.md", "Project guidance")]);
        let personal = tempfile::tempdir().unwrap();
        let agent = personal.path().canonicalize().unwrap();
        std::fs::write(agent.join("AGENTS.md"), "Agent guidance").unwrap();
        std::fs::create_dir_all(agent.join("skills/probe")).unwrap();
        std::fs::write(
            agent.join("skills/probe/SKILL.md"),
            "---\nname: probe\ndescription: Try this skill\n---\n",
        )
        .unwrap();
        let mut host = OpeningHost {
            agent_dir: Some(agent.clone()),
            package_root: Some(PathBuf::from("/package")),
            trust: InstructionTrust::Trusted,
            ..OpeningHost::workspace_only(&rig.work)
        };
        for granted in [false, true] {
            if granted {
                host.grant = InstructionGrant::of([rig.work.clone(), agent.clone()]);
            }
            let provider = Scripted::new([Step::Answer("ok")]);
            let mut composed = launch(&rig.deps).unwrap();
            composed.cfg = composed.cfg.with_stream_provider(provider.clone());
            let session = open_with_host(&rig.deps, composed, None, &host, &pi()).unwrap();
            block_on(session.prompt("hello")).unwrap();
            session.close();
            let seen = provider.seen();
            let system = systems(&seen[0]).join("\n");
            assert!(system.contains("Main documentation: /package/README.md"));
            assert!(system.contains("Project guidance"));
            assert_eq!(system.contains("Agent guidance"), granted);
            assert_eq!(system.contains("Try this skill"), granted);
            assert_eq!(users(&seen[0]), ["hello"]);
        }
    });
}
