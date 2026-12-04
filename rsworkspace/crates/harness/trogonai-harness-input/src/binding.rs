//! Turning what somebody typed into a bound skill token.

use trogonai_harness_host::Tracer;
use trogonai_harness_skills::SkillSource;
use trogonai_harness_types::Span;

use crate::editor::Editor;
use crate::entities::ReplacedRangeNotInTextError;

impl Editor {
    /// Writes `$name` over `replaced` and binds it to the skill at `path`.
    ///
    /// # Errors
    ///
    /// [`ReplacedRangeNotInTextError`] when `replaced` reaches past the composer.
    pub fn bind_skill_token(
        &mut self,
        tracer: &Tracer,
        replaced: Span,
        name: &str,
        path: impl Into<std::path::PathBuf>,
        display_source: Option<SkillSource>,
    ) -> Result<(), ReplacedRangeNotInTextError> {
        self.entities
            .bind_skill_token(tracer, &mut self.composer, replaced, name, path, display_source)?;
        self.history.clear();
        self.vertical.reset();
        self.pickers.reconcile_inline_picker_after_edit(&self.composer);
        self.pickers.reset_active_completion_index();
        self.rejection.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
