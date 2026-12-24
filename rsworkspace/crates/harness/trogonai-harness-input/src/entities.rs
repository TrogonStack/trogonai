//! What the composer text has embedded in it, and where each one sits.
//!
//! Two rules run through the whole file. A registration is only believed when
//! the text still spells out what it claims to be there, so an edit that rewrote
//! a placeholder by hand cannot leave a stale range behind that a later lookup
//! would trust. And an edit that lands strictly inside an entity destroys it
//! rather than stretching it, because half a placeholder stands for nothing.
//!
//! The pending auto separator is the third rule and the least obvious one. When
//! a completion inserts `$review ` it adds the trailing space itself, so the
//! space the person then types would be a second one. The insertion records that
//! it owes a space at that offset, and the next keystroke either claims it, in
//! which case nothing is typed and the debt is settled, or misses it, in which
//! case the debt is dropped and the space is typed normally.

use std::path::{Path, PathBuf};

use trogonai_harness_host::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_images::match_image_placeholder;
use trogonai_harness_skills::SkillSource;
use trogonai_harness_text::{Composer, is_word_character};
use trogonai_harness_types::{ImageId, ImageToken, Span};

use crate::constants::TRACE_SCOPE;
use crate::paste::{PasteId, PastedBlock, PastedBlocks};

/// A `$name` in the composer text that stands for an installed skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillToken {
    span: Span,
    name: String,
    path: PathBuf,
    display_source: Option<SkillSource>,
    owns_trailing_separator: bool,
}

impl SkillToken {
    /// Names the skill at `path` as the token written across `span`.
    #[must_use]
    pub fn new(
        span: Span,
        name: impl Into<String>,
        path: impl Into<PathBuf>,
        display_source: Option<SkillSource>,
    ) -> Self {
        Self {
            span,
            name: name.into(),
            path: path.into(),
            display_source,
            owns_trailing_separator: false,
        }
    }

    /// The bytes the token occupies, `$` included.
    #[must_use]
    pub const fn span(&self) -> Span {
        self.span
    }

    /// The same token, written across `span` instead.
    pub(crate) fn moved_to(&self, span: Span) -> Self {
        self.copied_to(span, self.owns_trailing_separator)
    }

    /// The same token, written across `span` and owing the space after it or not.
    ///
    /// Cutting a token out of the middle of a line takes the space the binding
    /// typed only when that space is being cut too, so the copy answers the
    /// question for itself rather than inheriting the original's answer.
    pub(crate) fn copied_to(&self, span: Span, owns_trailing_separator: bool) -> Self {
        Self {
            span,
            owns_trailing_separator,
            ..self.clone()
        }
    }

    /// The skill's name, without the leading `$`.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The file the name was bound to.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Which root the skill was found under, when a listing said.
    #[must_use]
    pub const fn display_source(&self) -> Option<SkillSource> {
        self.display_source
    }

    /// Whether the space after the token was typed by the binding, not the person.
    ///
    /// It matters twice: the next space typed there is swallowed rather than
    /// doubled, and deleting the token forward takes the space with it.
    #[must_use]
    pub const fn owns_trailing_separator(&self) -> bool {
        self.owns_trailing_separator
    }

    /// The same token, owning the separator that follows it.
    #[must_use]
    pub fn owning_trailing_separator(mut self) -> Self {
        self.owns_trailing_separator = true;
        self
    }

    /// Whether `text` still spells this token out at its own span.
    #[must_use]
    pub fn is_placed_in(&self, text: &str) -> bool {
        if !self.span.marks_text_in(text.len()) {
            return false;
        }
        text.get(self.span.start()..self.span.end())
            .and_then(|raw| raw.strip_prefix('$'))
            .is_some_and(|found| found == self.name)
    }
}

/// Whether `text` still spells `token` out at its own span.
///
/// An image token is [`trogonai_harness_types::ImageToken`], which cannot carry the check
/// itself because recognising the placeholder text belongs to `trogonai-harness-images`, so it
/// is a function here rather than a method there.
#[must_use]
pub fn image_token_is_placed_in(text: &str, token: ImageToken) -> bool {
    if !token.span.marks_text_in(text.len()) {
        return false;
    }
    match_image_placeholder(text, token.span.start()).is_some_and(|found| {
        found.id == token.id.get()
            && token
                .span
                .start()
                .checked_add(found.length)
                .is_some_and(|end| end == token.span.end())
    })
}

/// Which sort of thing a placeholder stands for, and which one.
///
/// Here the id belongs to the arm that has one, so there is no zero standing in for "not
/// applicable".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityKind {
    /// Text too large to show, held under this id.
    Paste(PasteId),
    /// An attached image, held under this id.
    Image(ImageId),
    /// An installed skill, named by the token itself.
    Skill,
}

/// A registered entity found in the composer text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entity {
    kind: EntityKind,
    index: usize,
    span: Span,
}

impl Entity {
    /// What the entity stands for.
    #[must_use]
    pub const fn kind(self) -> EntityKind {
        self.kind
    }

    /// Where it sits in the list of its own kind.
    #[must_use]
    pub const fn index(self) -> usize {
        self.index
    }

    /// The bytes it occupies.
    #[must_use]
    pub const fn span(self) -> Span {
        self.span
    }
}

/// What a lookup at one offset found.
enum Found<T> {
    /// A registration the text still spells out.
    Written(T),
    /// A registration the text has stopped backing.
    ///
    /// The lookup answers nothing rather than moving on to the next list: a
    /// registration and the text having come apart says the field's record of
    /// itself is wrong, and the next list's answer would be no more trustworthy.
    Stale,
    /// Nothing is registered there.
    Nothing,
}

/// The first entry at the offset `at_offset` picks out that `text` still backs.
fn first_written<'held, T: 'held>(
    held: impl Iterator<Item = (usize, &'held T)>,
    at_offset: impl Fn(&T) -> bool,
    written: impl Fn(&T) -> bool,
) -> Found<(usize, &'held T)> {
    let mut stale = false;
    for (index, entry) in held {
        if !at_offset(entry) {
            continue;
        }
        if written(entry) {
            return Found::Written((index, entry));
        }
        stale = true;
    }
    if stale { Found::Stale } else { Found::Nothing }
}

/// Which insertion is owed the space it typed on the person's behalf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutoSeparatorOwner {
    /// A file completion, which has nothing to update when the debt settles.
    File,
    /// A skill token, identified by where it starts.
    Skill { token_start: usize },
}

/// A space one insertion typed, that the next keystroke may claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PendingAutoSeparator {
    at: usize,
    owner: AutoSeparatorOwner,
}

/// The range a skill token was asked to replace is not text that is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the range to replace reaches past the composer text")]
pub struct ReplacedRangeNotInTextError;

/// The former name of [`ReplacedRangeNotInTextError`].
pub type ReplacedRangeNotInText = ReplacedRangeNotInTextError;

/// Everything a composer field has embedded in its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredEntities {
    pastes: PastedBlocks,
    images: Vec<ImageToken>,
    skills: Vec<SkillToken>,
    pending_auto_separator: Option<PendingAutoSeparator>,
    next_paste_id: PasteId,
}

impl Default for RegisteredEntities {
    fn default() -> Self {
        Self::new()
    }
}

impl RegisteredEntities {
    /// A field with nothing embedded in it.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pastes: PastedBlocks::new(),
            images: Vec::new(),
            skills: Vec::new(),
            pending_auto_separator: None,
            next_paste_id: PasteId::new(1),
        }
    }

    /// The pastes the field is holding.
    #[must_use]
    pub const fn pastes(&self) -> &PastedBlocks {
        &self.pastes
    }

    /// The image placeholders, in the order they appear.
    #[must_use]
    pub fn images(&self) -> &[ImageToken] {
        &self.images
    }

    /// The skill tokens, in the order they appear.
    #[must_use]
    pub fn skills(&self) -> &[SkillToken] {
        &self.skills
    }

    /// The number the next paste registered here will show.
    #[must_use]
    pub const fn next_paste_id(&self) -> PasteId {
        self.next_paste_id
    }

    /// Sets the number the next paste will show.
    pub const fn set_next_paste_id(&mut self, id: PasteId) {
        self.next_paste_id = id;
    }

    /// Forgets every image placeholder and skill token.
    ///
    /// Pastes stay: the text they stand for is still what the field would send.
    pub fn clear_image_and_skill_tokens(&mut self) {
        self.images.clear();
        self.skills.clear();
        self.pending_auto_separator = None;
    }

    /// Forgets every paste, without giving back the numbers they were shown as.
    ///
    /// The numbers stay handed out because a person who saw `[Pasted text #3]`
    /// should not be shown a different `#3` a moment later.
    pub(crate) fn clear_pastes(&mut self) {
        self.pastes.clear();
    }

    /// Forgets everything, for a field starting a new session.
    pub fn reset_for_session(&mut self, tracer: &Tracer) {
        self.clear_image_and_skill_tokens();
        if !self.pastes.is_empty() {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "pasted blocks dropped count={} reason=session_reset",
                self.pastes.len()
            );
        }
        self.pastes.clear();
        self.next_paste_id = PasteId::new(1);
    }

    /// Gives up on the space the last insertion typed being claimed.
    pub const fn discard_pending_auto_separator(&mut self) {
        self.pending_auto_separator = None;
    }

    /// The debt as it stands, so a caller can put it back if it changes its mind.
    ///
    /// Claiming a separator settles it either way: the space is swallowed, or
    /// the debt is dropped because the keystroke was something else. A bounded
    /// insertion has to try the claim before it knows whether it can accept the
    /// keystroke at all, so it needs the debt back when it turns out it cannot.
    pub(crate) const fn pending_auto_separator(&self) -> Option<PendingAutoSeparator> {
        self.pending_auto_separator
    }

    /// Puts a lifted debt back.
    pub(crate) const fn restore_pending_auto_separator(&mut self, pending: Option<PendingAutoSeparator>) {
        self.pending_auto_separator = pending;
    }

    /// Remembers a paste, in the order its placeholder appears.
    pub fn register_pasted_block(&mut self, block: PastedBlock) {
        self.pastes.register(block);
    }

    /// Remembers an image placeholder, in the order it appears.
    pub fn register_image_token(&mut self, token: ImageToken) {
        let at = position_for(&self.images, token.span, |held| held.span);
        self.images.insert(at, token);
    }

    /// Remembers a skill token, in the order it appears.
    pub fn register_skill_token(&mut self, token: SkillToken) {
        let at = position_for(&self.skills, token.span, SkillToken::span);
        self.skills.insert(at, token);
    }

    /// The number to give the paste after `blocks`, none of which may repeat one.
    ///
    /// `None` when the count would run past what a number can hold, which is
    /// what stops a restored history from handing out an id already in use.
    #[must_use]
    pub fn next_paste_id_after(&self, blocks: &[PastedBlock]) -> Option<PasteId> {
        let mut next = self.next_paste_id.number();
        for block in blocks {
            if block.id().number() >= next {
                next = block.id().number().checked_add(1)?;
            }
        }
        Some(PasteId::new(next))
    }

    /// Throws away what is registered and holds these instead.
    ///
    /// Taking them by value says the same thing and cannot leave a caller holding a list the
    /// state now owns.
    pub fn replace(&mut self, pastes: PastedBlocks, images: Vec<ImageToken>, skills: Vec<SkillToken>) {
        self.pastes = pastes;
        self.images = images;
        self.skills = skills;
        self.pending_auto_separator = None;
    }

    /// The entity beginning exactly at `at`, if `text` still backs it.
    #[must_use]
    pub fn entity_starting_at(&self, text: &str, at: usize) -> Option<Entity> {
        self.entity_where(text, |span| span.start() == at)
    }

    /// The entity ending exactly at `at`, if `text` still backs it.
    #[must_use]
    pub fn entity_ending_at(&self, text: &str, at: usize) -> Option<Entity> {
        self.entity_where(text, |span| span.end() == at)
    }

    /// The entity `at` falls strictly inside, if `text` still backs it.
    #[must_use]
    pub fn entity_containing(&self, text: &str, at: usize) -> Option<Entity> {
        self.entity_where(text, |span| span.contains(at))
    }

    /// The entity ending at `at` or holding it, whichever there is.
    #[must_use]
    pub fn entity_ending_at_or_containing(&self, text: &str, at: usize) -> Option<Entity> {
        self.entity_ending_at(text, at)
            .or_else(|| self.entity_containing(text, at))
    }

    /// The entity starting at `at` or holding it, whichever there is.
    #[must_use]
    pub fn entity_starting_at_or_containing(&self, text: &str, at: usize) -> Option<Entity> {
        self.entity_starting_at(text, at)
            .or_else(|| self.entity_containing(text, at))
    }

    /// The first entity `edit` shares any byte with.
    ///
    /// Unlike the lookups above this asks nothing of the text, because the
    /// caller is about to change the text and wants to know what that would
    /// break.
    #[must_use]
    pub fn entity_overlapping(&self, edit: Span) -> Option<Entity> {
        if let Some((index, block)) = self
            .pastes
            .blocks()
            .iter()
            .enumerate()
            .find(|(_, block)| block.span().overlaps(edit))
        {
            return Some(Entity {
                kind: EntityKind::Paste(block.id()),
                index,
                span: block.span(),
            });
        }
        if let Some((index, token)) = self
            .images
            .iter()
            .enumerate()
            .find(|(_, token)| token.span.overlaps(edit))
        {
            return Some(Entity {
                kind: EntityKind::Image(token.id),
                index,
                span: token.span,
            });
        }
        let (index, token) = self
            .skills
            .iter()
            .enumerate()
            .find(|(_, token)| token.span.overlaps(edit))?;
        Some(Entity {
            kind: EntityKind::Skill,
            index,
            span: token.span,
        })
    }

    /// Forgets `entity`, answering with the image whose attachment is now unused.
    pub fn remove(&mut self, tracer: &Tracer, entity: Entity) -> Option<ImageId> {
        match entity.kind {
            EntityKind::Paste(_) => {
                let removed = self.pastes.forget(entity.index)?;
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "placeholder backing dropped kind=paste id={} backing_bytes={} reason=atomic_entity_delete",
                    removed.id(),
                    removed.text().len()
                );
                None
            }
            EntityKind::Image(id) => {
                if entity.index >= self.images.len() {
                    return None;
                }
                self.images.remove(entity.index);
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "placeholder backing dropped kind=image id={} reason=atomic_entity_delete",
                    id.get()
                );
                Some(id)
            }
            EntityKind::Skill => {
                if entity.index < self.skills.len() {
                    self.skills.remove(entity.index);
                }
                None
            }
        }
    }

    /// Forgets every paste and image placeholder written wholly inside `range`.
    ///
    /// Answers with the images whose attachments nothing stands for any more,
    /// for the caller holding them to let go of. Skill tokens are left to
    /// [`Self::adjust_for_delete`], which the caller runs next: a skill token
    /// has no backing to drop, only a span to move or forget.
    ///
    /// This is what separates cutting a line from deleting one. A deletion that
    /// merely reaches into a placeholder destroys it; a cut takes the whole
    /// placeholder and hands its backing to whoever is holding the cut text, so
    /// the trace says which of the two happened.
    pub(crate) fn remove_backing_within(&mut self, tracer: &Tracer, range: Span) -> Vec<ImageId> {
        let mut index = 0;
        while index < self.pastes.len() {
            let block = &self.pastes.blocks()[index];
            let span = block.span();
            if span.is_empty() || !range.contains_span(span) {
                index += 1;
                continue;
            }
            let (id, backing_bytes) = (block.id(), block.text().len());
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "placeholder backing dropped kind=paste id={id} backing_bytes={backing_bytes} reason=atomic_line_delete"
            );
            self.pastes.forget(index);
        }

        let mut unused = Vec::new();
        let mut index = 0;
        while index < self.images.len() {
            let token = self.images[index];
            if token.span.is_empty() || !range.contains_span(token.span) {
                index += 1;
                continue;
            }
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "placeholder backing dropped kind=image id={} reason=atomic_line_delete",
                token.id.get()
            );
            self.images.remove(index);
            unused.push(token.id);
        }
        unused
    }

    /// Forgets the skill token `at` falls strictly inside, leaving its text.
    ///
    /// What is left is the `$name` the person typed, which is now theirs to edit
    /// rather than an atomic thing an arrow key steps over.
    pub fn convert_skill_token_containing(&mut self, at: usize) {
        if let Some(index) = self.skill_token_index_containing(at) {
            self.skills.remove(index);
        }
    }

    /// Moves every registration for `byte_len` bytes arriving at `at`.
    ///
    /// A registration the insertion landed inside is forgotten rather than
    /// stretched.
    pub fn shift_for_insert(&mut self, tracer: &Tracer, at: usize, byte_len: usize) {
        if byte_len == 0 {
            return;
        }

        let mut index = 0;
        while index < self.skills.len() {
            let projected = {
                let token = &mut self.skills[index];
                if token.owns_trailing_separator && at == token.span.end() {
                    token.owns_trailing_separator = false;
                }
                token.span.after_insert(at, byte_len)
            };
            match projected {
                Some(span) => {
                    self.skills[index].span = span;
                    index += 1;
                }
                None => {
                    self.skills.remove(index);
                }
            }
        }

        let mut index = 0;
        while index < self.pastes.len() {
            let block = &self.pastes.blocks()[index];
            let projected = block.span().after_insert(at, byte_len);
            let (id, backing_bytes) = (block.id(), block.text().len());
            match projected {
                Some(span) => {
                    self.pastes.blocks_mut()[index].move_to(span);
                    index += 1;
                }
                None => {
                    trace_log!(
                        tracer,
                        TRACE_SCOPE,
                        "placeholder backing dropped kind=paste id={id} backing_bytes={backing_bytes} reason=interior_insert"
                    );
                    self.pastes.forget(index);
                }
            }
        }

        let mut index = 0;
        while index < self.images.len() {
            let token = self.images[index];
            match token.span.after_insert(at, byte_len) {
                Some(span) => {
                    self.images[index].span = span;
                    index += 1;
                }
                None => {
                    trace_log!(
                        tracer,
                        TRACE_SCOPE,
                        "placeholder registration dropped kind=image id={} reason=interior_insert",
                        token.id.get()
                    );
                    self.images.remove(index);
                }
            }
        }
    }

    /// Moves every registration back for `deleted` being taken out of the text.
    ///
    /// A registration the deletion touched at all is forgotten.
    pub fn adjust_for_delete(&mut self, tracer: &Tracer, deleted: Span) {
        let mut index = 0;
        while index < self.skills.len() {
            let projected = {
                let token = &mut self.skills[index];
                if token.owns_trailing_separator
                    && deleted.start() <= token.span.end()
                    && deleted.end() > token.span.end()
                {
                    token.owns_trailing_separator = false;
                }
                token.span.after_delete(deleted)
            };
            match projected {
                Some(span) => {
                    self.skills[index].span = span;
                    index += 1;
                }
                None => {
                    self.skills.remove(index);
                }
            }
        }

        let mut index = 0;
        while index < self.pastes.len() {
            let block = &self.pastes.blocks()[index];
            let projected = block.span().after_delete(deleted);
            let (id, backing_bytes) = (block.id(), block.text().len());
            match projected {
                Some(span) => {
                    self.pastes.blocks_mut()[index].move_to(span);
                    index += 1;
                }
                None => {
                    trace_log!(
                        tracer,
                        TRACE_SCOPE,
                        "placeholder backing dropped kind=paste id={id} backing_bytes={backing_bytes} reason=range_delete"
                    );
                    self.pastes.forget(index);
                }
            }
        }

        let mut index = 0;
        while index < self.images.len() {
            let token = self.images[index];
            match token.span.after_delete(deleted) {
                Some(span) => {
                    self.images[index].span = span;
                    index += 1;
                }
                None => {
                    trace_log!(
                        tracer,
                        TRACE_SCOPE,
                        "placeholder registration dropped kind=image id={} reason=range_delete",
                        token.id.get()
                    );
                    self.images.remove(index);
                }
            }
        }
    }

    /// Writes `$name` over `replaced` and registers it as a skill token.
    ///
    /// The whole thing is one step on purpose: the text, the cursor, the
    /// registration and the separator debt all move together, so no reader can
    /// see a token registered over text that does not spell it out yet.
    ///
    /// # Errors
    ///
    /// [`ReplacedRangeNotInTextError`] when `replaced` reaches past the composer.
    pub fn bind_skill_token(
        &mut self,
        tracer: &Tracer,
        composer: &mut Composer,
        replaced: Span,
        name: &str,
        path: impl Into<PathBuf>,
        display_source: Option<SkillSource>,
    ) -> Result<(), ReplacedRangeNotInTextError> {
        if replaced.end() > composer.len() {
            return Err(ReplacedRangeNotInTextError);
        }

        let separator = should_append_skill_token_separator(composer.text(), replaced.end());
        let token_len = 1 + name.len();
        let inserted_len = token_len + usize::from(separator);
        let mut raw = String::with_capacity(inserted_len);
        raw.push('$');
        raw.push_str(name);
        if separator {
            raw.push(' ');
        }

        let start = replaced.start();
        let span = start
            .checked_add(token_len)
            .and_then(|end| Span::new(start, end))
            .ok_or(ReplacedRangeNotInTextError)?;

        self.pending_auto_separator = None;
        if !replaced.is_empty() {
            self.adjust_for_delete(tracer, replaced);
            composer.delete_range(replaced.start(), replaced.end());
        }
        composer.set_cursor(start);
        self.convert_skill_token_containing(start);
        composer.insert(&raw);
        self.shift_for_insert(tracer, start, raw.len());

        let mut token = SkillToken::new(span, name, path, display_source);
        token.owns_trailing_separator = separator;
        self.register_skill_token(token);

        composer.set_cursor(start + inserted_len);
        if separator {
            self.pending_auto_separator = Some(PendingAutoSeparator {
                at: start + token_len,
                owner: AutoSeparatorOwner::Skill { token_start: start },
            });
        }
        Ok(())
    }

    /// Records that a file completion typed the space now sitting at `at`.
    ///
    /// A cursor that is not just past that space means the completion is not
    /// what the field is holding any more, and the debt is dropped.
    pub fn mark_file_completion_separator(&mut self, text: &str, cursor: usize, at: usize) {
        if text.as_bytes().get(at) != Some(&b' ') || cursor != at + 1 {
            self.pending_auto_separator = None;
            return;
        }
        self.pending_auto_separator = Some(PendingAutoSeparator {
            at,
            owner: AutoSeparatorOwner::File,
        });
    }

    /// Whether typing `typed` settles the space an insertion already put there.
    ///
    /// A claim swallows the keystroke: the caller inserts nothing. Anything else
    /// drops the debt, so a space typed later in the same place is typed for
    /// real.
    pub fn claim_pending_auto_separator(&mut self, text: &str, cursor: usize, typed: char) -> bool {
        let Some(pending) = self.pending_auto_separator else {
            return false;
        };
        self.pending_auto_separator = None;
        if typed != ' ' || text.as_bytes().get(pending.at) != Some(&b' ') || cursor != pending.at + 1 {
            return false;
        }

        if let AutoSeparatorOwner::Skill { token_start } = pending.owner {
            let Some(index) = self.skill_token_index_starting_at(token_start) else {
                return false;
            };
            let token = &mut self.skills[index];
            if token.span.end() != pending.at || !token.owns_trailing_separator {
                return false;
            }
            token.owns_trailing_separator = false;
        }
        true
    }

    /// How far a forward delete at `cursor` reaches to take `entity` whole.
    ///
    /// A skill token deleted from its own start takes the space it typed with
    /// it, so the line does not keep a space nobody asked for.
    #[must_use]
    pub fn atomic_forward_delete_end(&self, text: &str, cursor: usize, entity: Entity) -> usize {
        if cursor != entity.span.start() || entity.kind != EntityKind::Skill {
            return entity.span.end();
        }
        let Some(token) = self.skills.get(entity.index) else {
            return entity.span.end();
        };
        if !token.owns_trailing_separator || text.as_bytes().get(token.span.end()) != Some(&b' ') {
            return entity.span.end();
        }
        token.span.end() + 1
    }

    fn entity_where(&self, text: &str, selects: impl Fn(Span) -> bool) -> Option<Entity> {
        match first_written(
            self.pastes.blocks().iter().enumerate(),
            |block| selects(block.span()),
            |block| block.is_placed_in(text),
        ) {
            Found::Written((index, block)) => {
                return Some(Entity {
                    kind: EntityKind::Paste(block.id()),
                    index,
                    span: block.span(),
                });
            }
            Found::Stale => return None,
            Found::Nothing => {}
        }
        match first_written(
            self.images.iter().enumerate(),
            |token| selects(token.span),
            |token| image_token_is_placed_in(text, *token),
        ) {
            Found::Written((index, token)) => {
                return Some(Entity {
                    kind: EntityKind::Image(token.id),
                    index,
                    span: token.span,
                });
            }
            Found::Stale => return None,
            Found::Nothing => {}
        }
        match first_written(
            self.skills.iter().enumerate(),
            |token| selects(token.span),
            |token| token.is_placed_in(text),
        ) {
            Found::Written((index, token)) => Some(Entity {
                kind: EntityKind::Skill,
                index,
                span: token.span,
            }),
            Found::Stale | Found::Nothing => None,
        }
    }

    fn skill_token_index_starting_at(&self, start: usize) -> Option<usize> {
        self.skills
            .iter()
            .take_while(|token| token.span.start() <= start)
            .position(|token| token.span.start() == start)
    }

    fn skill_token_index_containing(&self, at: usize) -> Option<usize> {
        self.skills
            .iter()
            .take_while(|token| token.span.start() < at)
            .position(|token| token.span.contains(at))
    }
}

/// How many bytes binding `name` over a range ending at `replace_end` writes.
///
/// A caller checks this against the field's ceiling before binding, so a token
/// that will not fit is refused rather than half written.
#[must_use]
pub fn skill_token_inserted_len(text: &str, replace_end: usize, name: &str) -> usize {
    1 + name.len() + usize::from(should_append_skill_token_separator(text, replace_end))
}

/// Where a span belongs in a list already ordered by where its entries start.
fn position_for<T>(held: &[T], span: Span, span_of: impl Fn(&T) -> Span) -> usize {
    held.iter()
        .position(|entry| span_of(entry).start() >= span.start())
        .unwrap_or(held.len())
}

/// Whether a skill token written up to `replace_end` should type its own space.
///
/// At the end of the text, or before a word, the person is going to want one.
/// Before whitespace they already have one, and before punctuation a space would
/// separate the token from something it belongs to.
fn should_append_skill_token_separator(text: &str, replace_end: usize) -> bool {
    let Some(next) = text.get(replace_end..).and_then(|rest| rest.chars().next()) else {
        return true;
    };
    if is_whitespace_scalar(next) {
        return false;
    }
    is_word_character(next)
}

const fn is_whitespace_scalar(scalar: char) -> bool {
    matches!(scalar, ' ' | '\t' | '\n' | '\r')
}

#[cfg(test)]
mod tests;
