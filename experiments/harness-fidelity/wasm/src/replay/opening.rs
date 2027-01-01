//! Use the same opening renderers, paths and grants as the controlled CLI runs.
use super::{Fixture, Opening};
use anyhow::{Result, bail};
use std::{path::Path, sync::Arc};
use trogonai_harness_acp::embedding::SessionRuntime;
use trogonai_harness_freehand::{freehand_instructions, freehand_opening, freehand_skill_roots};
use trogonai_harness_host::{FileSystem, memory::OfflineTransport};
use trogonai_harness_pi::{
    pi_append_candidates, pi_instructions, pi_opening, pi_replace_candidates, pi_skill_roots,
};
use trogonai_harness_style::{
    InstructionDiscovery, InstructionGrant, InstructionOrigin, InstructionTrust, OpeningDocs,
    OpeningModel, SkillRoot, Style, StyleSession,
};

impl Fixture {
    pub(super) async fn open_style(
        &self,
        opening: Opening,
        style: &Style,
        runtime: SessionRuntime<OfflineTransport>,
        files: Arc<dyn FileSystem>,
        resume: bool,
    ) -> Result<StyleSession<OfflineTransport>> {
        let trust = match self.trust.as_str() {
            "trusted" => InstructionTrust::Trusted,
            "untrusted" => InstructionTrust::Untrusted,
            _ => bail!("unknown trust input"),
        };
        let cwd = &self.cwd;
        let root = &self.project;
        if opening == Opening::FreeHand {
            let user = self.home.join("AGENTS.md");
            let skills_dir = self.home.join("skills");
            let discovery = InstructionDiscovery {
                workspace: root,
                project_root: Some(root),
                user_file: Some(&user),
                grant: InstructionGrant::of([root.clone(), user.clone(), skills_dir.clone()]),
                trust,
                ..freehand_instructions(cwd)
            };
            let mut skills = vec![SkillRoot {
                directory: skills_dir,
                origin: InstructionOrigin::User,
            }];
            if root != cwd {
                skills.extend(freehand_skill_roots(root));
            }
            skills.extend(freehand_skill_roots(cwd));
            let mut opening = freehand_opening(cwd, &skills);
            opening.facts.shell = Some("bash");
            opening.facts.date = Some(&self.date);
            opening.facts.os = Some(&self.os);
            opening.facts.arch = Some(&self.arch);
            opening.facts.git_root = Some(root);
            Ok(StyleSession::open_in(
                style,
                runtime,
                files,
                &discovery,
                &opening,
                &self.private,
                resume,
            )
            .await?)
        } else {
            let agent = self.home.join(".pi/agent");
            let discovery = InstructionDiscovery {
                workspace: root,
                grant: InstructionGrant::of([root.clone(), agent.clone()]),
                trust,
                agent_dir: Some(&agent),
                ..pi_instructions(cwd)
            };
            let mut skills = pi_skill_roots(cwd);
            skills.push(SkillRoot {
                directory: agent.join("skills"),
                origin: InstructionOrigin::Agent,
            });
            let mut replace = pi_replace_candidates(cwd);
            let mut append = pi_append_candidates(cwd);
            replace.push(agent.join("SYSTEM.md"));
            append.push(agent.join("APPEND_SYSTEM.md"));
            let mut opening = pi_opening(cwd, &skills, &replace, &append);
            let package = Path::new("/opt/pi/packages/coding-agent");
            let (readme, docs, examples) = (
                package.join("README.md"),
                package.join("docs"),
                package.join("examples"),
            );
            opening.facts.docs = Some(OpeningDocs {
                readme: &readme,
                docs: &docs,
                examples: &examples,
            });
            opening.facts.model = Some(OpeningModel {
                id: &self.model.id,
                name: &self.model.id,
                provider: "loopback",
            });
            Ok(StyleSession::open_in(
                style,
                runtime,
                files,
                &discovery,
                &opening,
                &self.private,
                resume,
            )
            .await?)
        }
    }
}
