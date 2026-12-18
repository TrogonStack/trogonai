use super::*;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    net::Ipv4Addr,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::Mutex};

#[derive(clap::Args)]
pub struct Serve {
    #[arg(long, default_value_t = 9153)]
    port: u16,
    #[arg(long)]
    directory: PathBuf,
    #[arg(long)]
    trust: PathBuf,
    #[arg(long)]
    target: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Pin {
    project: String,
    incarnation: String,
    position: u64,
    generation: u64,
    artifact: String,
    deployment: String,
    expires_at: u64,
}

impl Pin {
    fn permits(&self, mut incoming: Self, now: u64) -> bool {
        if incoming.expires_at <= now || incoming.expires_at > self.expires_at {
            return false;
        }
        incoming.expires_at = self.expires_at;
        incoming == *self
    }
}

#[derive(Serialize)]
struct Configuration<'a> {
    port: u16,
    root: &'a Path,
    pin: &'a Pin,
}

fn install(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("missing runtime directory")?;
    let incoming = parent.join(format!(".incoming-{}", uuid::Uuid::new_v4().simple()));
    let mut file = fs::File::create_new(&incoming)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(incoming, path)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

struct Active {
    head: u64,
    checked: Instant,
    pin: Pin,
}

struct Runtime {
    store: JetStreamJournal,
    project: String,
    args: Serve,
    active: Mutex<Option<Active>>,
}

impl Runtime {
    async fn refresh(&self, incoming: Option<Pin>) -> Result<()> {
        let mut active = self.active.lock().await;
        let head = self.store.project_head(&self.project).await?;
        if active
            .as_ref()
            .is_none_or(|a| a.head != head || a.checked.elapsed() >= Duration::from_secs(60))
        {
            let next = self.verify().await?;
            if let Some(previous) = active.as_ref() {
                ensure!(
                    next.head >= previous.head
                        && next.pin.expires_at >= previous.pin.expires_at
                        && next.pin.generation == previous.pin.generation
                        && next.pin.position == previous.pin.position
                        && next.pin.deployment == previous.pin.deployment
                        && next.pin.artifact == previous.pin.artifact,
                    "incompatible route renewal"
                );
            }
            if active.as_ref().is_none_or(|a| a.head != next.head) {
                let config = Configuration {
                    port: self.args.port,
                    root: &self.args.directory,
                    pin: &next.pin,
                };
                install(&self.args.directory.join("route.json"), &serde_json::to_vec(&config)?)?;
            }
            *active = Some(next);
        }
        let pin = &active.as_ref().context("no route")?.pin;
        let time = now()?;
        ensure!(
            pin.expires_at > time && incoming.is_none_or(|request| pin.permits(request, time)),
            "stale route"
        );
        Ok(())
    }

    async fn verify(&self) -> Result<Active> {
        let history = History::load(&self.store, &self.project).await?;
        let release = Release::verify(&self.store, &history, &self.args.trust).await?;
        let grant = release.authorized(&self.store, &history, &self.args.target).await?;
        let folder = self.args.directory.join("scheduler");
        fs::create_dir_all(&folder)?;
        ensure!(folder.symlink_metadata()?.is_dir(), "unsafe Scheduler directory");
        let path = folder.join(format!("{}.wasm", grant.artifact));
        if !path.try_exists()? {
            install(&path, &release.build.component)?;
        }
        ensure!(
            read_file(&path, 64 << 20)? == release.build.component,
            "runtime component differs from signed build"
        );
        ensure!(
            self.store.project_head(&self.project).await? == history.state.head && grant.expires_at > now()?,
            "release changed during verification"
        );
        Ok(Active {
            head: history.state.head,
            checked: Instant::now(),
            pin: Pin {
                project: self.project.clone(),
                incarnation: self.store.incarnation(),
                position: grant.release_position,
                generation: grant.generation,
                artifact: grant.artifact,
                deployment: grant.deployment,
                expires_at: grant.expires_at,
            },
        })
    }
}

async fn authorize(State(runtime): State<Arc<Runtime>>, headers: HeaderMap, Json(pin): Json<Pin>) -> StatusCode {
    let host = format!("127.0.0.1:{}", runtime.args.port);
    if !headers.get("host").is_some_and(|h| h == host.as_str())
        || !headers
            .get("origin")
            .is_some_and(|h| h == format!("http://{host}").as_str())
        || !headers.get("x-verification-action").is_some_and(|h| h == "review")
    {
        return StatusCode::FORBIDDEN;
    }
    match runtime.refresh(Some(pin)).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(_) => StatusCode::CONFLICT,
    }
}

pub async fn serve(store: JetStreamJournal, project: &str, args: Serve) -> Result<()> {
    ensure!(
        args.port > 0
            && args.directory.is_absolute()
            && args.directory.symlink_metadata()?.is_dir()
            && valid_token(&args.target),
        "expected a destination and absolute mounted route directory"
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, args.port)).await?;
    let config = args.directory.join("route.json");
    match fs::remove_file(&config) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let runtime = Arc::new(Runtime {
        store,
        project: project.into(),
        args,
        active: Mutex::new(None),
    });
    runtime.refresh(None).await?;
    let router = Router::new()
        .route("/api/scheduler/route", post(authorize))
        .layer(DefaultBodyLimit::max(8192))
        .with_state(runtime.clone());
    let result = tokio::select! {
        result = axum::serve(listener, router).into_future() => result.map_err(anyhow::Error::from),
        result = async {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                runtime.refresh(None).await?;
            }
        } => result,
        _ = tokio::signal::ctrl_c() => Ok(()),
    };
    fs::remove_file(config)?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pin(expiry: u64) -> Pin {
        Pin {
            project: "project".into(),
            incarnation: "incarnation".into(),
            position: 58,
            generation: 1,
            artifact: "component".into(),
            deployment: "deployment".into(),
            expires_at: expiry,
        }
    }
    #[test]
    fn installing_a_renewal_keeps_the_previous_reader_consistent() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let file = directory.path().join("route.json");
        install(&file, b"original")?;
        let mut previous = fs::File::open(&file)?;
        install(&file, b"renewal")?;
        assert_eq!(std::io::read_to_string(&mut previous)?, "original");
        assert_eq!(fs::read(file)?, b"renewal");
        Ok(())
    }

    #[test]
    fn overlap_never_extends_a_request_or_changes_its_target() {
        assert!(pin(80).permits(pin(60), 59));
        assert!(!pin(80).permits(pin(60), 60));
        assert!(!pin(80).permits(pin(81), 59));
        assert!(!pin(80).permits(
            Pin {
                generation: 2,
                ..pin(60)
            },
            59
        ));
        assert!(!pin(80).permits(
            Pin {
                project: "other".into(),
                ..pin(60)
            },
            59
        ));
    }
}
