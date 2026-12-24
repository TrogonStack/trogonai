use super::{AuthorizeRoute, Context, ObjectPin, Project, valid_token};

fn digest(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl Project {
    pub fn route_eligible(&self) -> bool {
        self.withdrawn.is_empty()
            && !self.lifecycle.view().iter().any(|row| row.held)
            && ["design-proof", "source-proof"].iter().all(|key| {
                self.proofs
                    .manifest(key)
                    .is_some_and(|subject| self.published(key, subject))
            })
    }

    pub fn current_route(&self, now: u64) -> Option<&AuthorizeRoute> {
        let route = self.route.as_ref()?;
        (self.route_eligible()
            && route.expires_at > now
            && route.release_position.checked_add(self.version("route", &route.target)) == Some(self.position))
        .then_some(route)
    }

    pub(super) fn validate_route(
        &self,
        ctx: &Context<'_>,
        grant: &AuthorizeRoute,
        pins: &[ObjectPin],
    ) -> Result<(), String> {
        let (position, completed) = self.completion.as_ref().ok_or("missing completed release")?;
        if ctx.role != "publisher"
            || ctx.actor != "route-publisher"
            || ctx.kind != "route"
            || ctx.key != grant.target
            || !valid_token(&grant.target)
            || !self.route_eligible()
            || *position != grant.release_position
            || completed.generation != grant.generation
            || completed.health_ref != grant.artifact
            || completed.deployment_ref != grant.deployment
            || !digest(&grant.release_digest, 64)
            || !digest(&grant.base, 40)
            || !digest(&grant.merged, 40)
            || grant.base == grant.merged
            || !digest(&grant.candidate, 64)
            || !digest(&grant.report, 64)
            || !matches!(pins, [report, signature] if report.digest == grant.report
                && (1..=32768).contains(&report.length) && (1..=4096).contains(&signature.length))
            || grant.expires_at <= ctx.now
            || grant.expires_at > ctx.now.saturating_add(30 * 86_400)
        {
            return Err("missing, invalid or restricted route authority".into());
        }
        if let Some(previous) = &self.route {
            let mut renewal = previous.clone();
            renewal.expires_at = grant.expires_at;
            if &renewal != grant || self.current_route(ctx.now).is_none() || grant.expires_at <= previous.expires_at {
                return Err("renewal must overlap and extend the same live grant".into());
            }
        } else if self.position != *position || grant.release_digest != hex::encode(&self.digest) {
            return Err("release changed before promotion".into());
        }
        Ok(())
    }
}
