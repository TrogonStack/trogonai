//! Explicit opening inputs for the two isolated launchers.

use std::env;
use std::path::PathBuf;

use trogonai_harness_style::{InstructionGrant, InstructionTrust, OpeningHost};

pub(super) fn host(style: &str) -> Option<OpeningHost> {
    let project = PathBuf::from(env::var_os("FIXTURE_PROJECT")?);
    let home = PathBuf::from(env::var_os("FIXTURE_HOME")?);
    let tree = project.parent()?;
    if !project.is_absolute()
        || project != tree.join("workspace")
        || home != tree.join("home")
        || !env::current_dir().ok()?.starts_with(&project)
        || env::var_os("HOME")? != home.as_os_str()
    {
        return None;
    }
    let trust = match env::var("FIXTURE_TRUST").ok()?.as_str() {
        "trusted" => InstructionTrust::Trusted,
        "untrusted" => InstructionTrust::Untrusted,
        _ => return None,
    };
    let (agent, package_root, grant) = match style {
        "FreeHand" => {
            let grant = InstructionGrant::of([
                project.clone(),
                home.join("AGENTS.md"),
                home.join("skills"),
            ]);
            (home, None, grant)
        }
        "Pi" => {
            let agent = home.join(".pi/agent");
            let grant = InstructionGrant::of([project.clone(), agent.clone()]);
            (
                agent,
                Some(PathBuf::from("/opt/pi/packages/coding-agent")),
                grant,
            )
        }
        _ => return None,
    };
    Some(OpeningHost {
        grant,
        trust,
        project_root: Some(project),
        agent_dir: Some(agent),
        package_root,
        os: Some(env::var("FIXTURE_OS").ok()?),
        arch: Some(env::var("FIXTURE_ARCH").ok()?),
        date: Some(env::var("FIXTURE_DATE").ok()?),
    })
}
