//! What telemetry may say a call did with a skill.

use trogonai_harness_types::skill_use::SkillUse;

use crate::contract::resource_path_or_main;
use crate::diagnostic::{resource_is_skill_file, skill_resource_segments};
use crate::skill::SkillName;

/// The skill `name` and, for a read of one of its resources, `resource`, as
/// telemetry reports them, or `None` when either is not one a skill could have.
///
/// Both leave the machine, so the name must be a skill name and the resource a
/// path inside a skill, written with `/` whichever separator it came with. A
/// skill's own file, like an absent or empty resource, is a load of the skill. A
/// resource that is not inside a skill drops the whole report rather than
/// half of it: a read reported under the skill's name alone would read as a
/// load.
#[must_use]
pub fn skill_use(name: &str, resource: Option<&str>) -> Option<SkillUse> {
    let name = SkillName::new(name).ok()?;
    match resource
        .map(|resource| resource_path_or_main(Some(resource)))
        .filter(|resource| !resource_is_skill_file(resource))
    {
        Some(resource) => Some(SkillUse::reading(
            name.as_str(),
            skill_resource_segments(resource).ok()?.join("/"),
        )),
        None => Some(SkillUse::loaded(name.as_str())),
    }
}

#[cfg(test)]
mod tests;
