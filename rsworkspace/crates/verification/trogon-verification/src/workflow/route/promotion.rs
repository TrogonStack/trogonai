use super::*;
use crate::wire::command::Action;
use std::{collections::BTreeMap, io::Write, path::PathBuf};
use trogon_std::env::{ReadEnv, SystemEnv};

const REQUIRED: [&str; 7] = [
    "scheduler-proof",
    "journal-source-proof",
    "decider-store",
    "scheduler-journal",
    "journal-tlc",
    "journal-lean",
    "hydro",
];

#[derive(clap::Args)]
pub struct Prepare {
    #[arg(long)]
    trust: PathBuf,
    #[arg(long)]
    target: String,
    #[arg(long)]
    merged: String,
    #[arg(long)]
    store: PathBuf,
    #[arg(long)]
    receipt: String,
    #[arg(long)]
    expires_at: u64,
    /// New file to send to the independent publisher.
    #[arg(long)]
    output: PathBuf,
}

#[derive(serde::Deserialize)]
struct Report {
    schema: u32,
    base: String,
    merged: String,
    tree: String,
    candidate: String,
    changed: Vec<String>,
    receipts: BTreeMap<String, String>,
    fingerprints: BTreeMap<String, String>,
    required: Vec<String>,
    regressions: String,
}

fn hex_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn check_report(bytes: &[u8], release: &Release, grant: &AuthorizeRoute) -> Result<()> {
    let report: Report = serde_json::from_slice(bytes)?;
    ensure!(
        digest(bytes) == grant.report
            && report.schema == 1
            && report.merged == grant.merged
            && report.base == grant.base
            && report.candidate == grant.candidate
            && report.tree == release.build.tree
            && report.changed == [super::super::constants::RESUME]
            && report.required == REQUIRED
            && hex_digest(&report.regressions)
            && [&report.receipts, &report.fingerprints]
                .into_iter()
                .all(|inventory| inventory.len() == REQUIRED.len()
                    && REQUIRED
                        .iter()
                        .all(|&k| inventory.get(k).is_some_and(|v| hex_digest(v)))),
        "incomplete merged qualification or different build tree"
    );
    Ok(())
}

impl Release {
    fn grant(&self, args: &Prepare) -> AuthorizeRoute {
        AuthorizeRoute {
            target: args.target.clone(),
            release_position: self.position,
            release_digest: self.completion.clone(),
            generation: self.route.generation,
            deployment: self.route.deployment_ref.clone(),
            artifact: self.route.artifact_ref.clone(),
            base: self.base.clone(),
            merged: args.merged.clone(),
            candidate: self.candidate.clone(),
            report: args.receipt.clone(),
            expires_at: args.expires_at,
        }
    }

    pub(super) async fn authorized(
        &self,
        store: &JetStreamJournal,
        history: &History,
        target: &str,
    ) -> Result<AuthorizeRoute> {
        let grant = history.state.current_route(now()?).context("no live route grant")?;
        ensure!(
            grant.target == target
                && grant.release_position == self.position
                && grant.release_digest == self.completion
                && grant.candidate == self.candidate
                && grant.base == self.base,
            "different release or destination"
        );
        let start = usize::try_from(self.position)?;
        let grants = history.rows.get(start..).context("missing route history")?;
        let first = grants.first().context("no promotion")?;
        ensure!(
            first.decided_at < self.route.expires_at,
            "release expired before promotion"
        );
        for row in grants {
            ensure!(
                row.kind == "route" && row.key == target,
                "unexpected decision after promotion"
            );
            attest::signature(store, &history.state.policy, &self.publisher, row).await?;
        }
        let report = first.pins.first().context("missing promotion evidence")?;
        check_report(&object(store, &first.project, report).await?, self, grant)?;
        Ok(grant.clone())
    }
}

pub async fn prepare(store: &JetStreamJournal, project: &str, args: Prepare) -> Result<()> {
    ensure!(
        valid_token(&args.target)
            && hex_digest(&args.receipt)
            && args.merged.len() == 40
            && args.merged.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid promotion input"
    );
    let history = History::load(store, project).await?;
    let release = Release::verify(store, &history, &args.trust).await?;
    let grant = release.grant(&args);
    let state = &history.state;
    if state.route.is_some() {
        let mut previous = release.authorized(store, &history, &args.target).await?;
        ensure!(
            previous.expires_at < grant.expires_at,
            "renewal must extend the current grant"
        );
        previous.expires_at = grant.expires_at;
        ensure!(previous == grant, "renewal cannot change release inputs");
    } else {
        ensure!(
            state.position == release.position && release.route.expires_at > now()?,
            "release expired or changed"
        );
    }
    let script = Path::new("projects/verification-platform/merged.py");
    ensure!(
        read_file(script, 256 << 10)?
            == include_bytes!("../../../../../../../projects/verification-platform/merged.py"),
        "run prepare-route at the trusted merged checkout root"
    );
    let mut command = tokio::process::Command::new("python3");
    command.env_clear();
    for name in [
        "PATH",
        "HOME",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "AENEAS_DIR",
        "TMPDIR",
        "CARGO_BUILD_JOBS",
        "CI",
        "GITHUB_ACTIONS",
        "BUILD_WORKSPACE_DIRECTORY",
        "DOCKER_HOST",
    ] {
        if let Some(value) = SystemEnv.var_os(name) {
            command.env(name, value);
        }
    }
    let result = command
        .arg("-B")
        .arg(script)
        .args([
            "check",
            "--base",
            &release.base,
            "--merged",
            &grant.merged,
            "--candidate",
            &release.candidate,
            "--receipt",
            &grant.report,
            "--store",
        ])
        .arg(&args.store)
        .kill_on_drop(true)
        .output()
        .await?;
    ensure!(
        result.status.success(),
        "merged checkout or producer receipts failed revalidation"
    );
    let bytes = read_file(&args.store.join(&args.receipt), 32768)?;
    check_report(&bytes, &release, &grant)?;
    let pin = if let Some(pin) = state.pins.values().find(|pin| pin.digest == grant.report) {
        pin.clone()
    } else {
        store.stage(project, &bytes).await?.into()
    };
    let current = now()?;
    ensure!(
        grant.expires_at > current
            && grant.expires_at <= current.saturating_add(30 * 86_400)
            && (state.current_route(current).is_some()
                || (state.route.is_none() && release.route.expires_at > current))
            && store.project_head(project).await? == state.head,
        "expired or changed release"
    );
    let cmd = Command {
        project: project.into(),
        kind: "route".into(),
        key: args.target.clone(),
        id: format!("route-{}", digest(&grant.encode_to_vec())),
        expected_version: state.version("route", &args.target),
        correlation: super::super::constants::CHANGE.into(),
        cause: "promote".into(),
        pins: vec![pin],
        action: Some(Action::AuthorizeRoute(grant)),
    };
    let request = review::Request::new(store, &state.policy, state.head, "route-publisher", "publisher", cmd);
    let mut file = std::fs::File::create_new(args.output)?;
    file.write_all(request.document()?.as_bytes())?;
    file.sync_all()?;
    Ok(())
}
