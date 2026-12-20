//! Writes a session the way the runtime did before the conversation format.
//!
//! Nothing in the crate writes this format any more, but sessions stored in it
//! still have to open. This puts one on disk for the tests that read it back.

use std::num::NonZeroU64;

use trogonai_harness_host::Entropy;
use trogonai_harness_host::private_state::{LeafName, PrivateStore};
use trogonai_harness_session::authority::event_file_stat;
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::event_log::{
    Envelope, Event, EventIdentifier, IdentifierSequence, ReplacementReason, ReplacementWriteOptions, SessionStarted,
    encode_frame, write_state_replacement,
};
use trogonai_harness_session::log_markers::{
    AUTHORITY_FILE, AuthorityMarker, AuthoritySource, CHECKPOINT_FILE, COMMIT_LOCK_FILE, DecodedWatermark, EVENTS_FILE,
    MANIFEST_FILE, SESSION_LOCK_FILE, watermark_name,
};
use trogonai_harness_session::projection::{
    Checkpoint, Manifest, ManifestCheckpoint, encode_checkpoint, encode_manifest, event_file_stat_fingerprint,
};
use trogonai_harness_session::replay::CommitPosition;
use trogonai_harness_types::hash::ContentHash;

/// Writes `state` into `directory` as a complete event-log session, and says
/// where its committed log ends.
pub async fn write_event_log_session(
    directory: &PrivateStore,
    state: &DurableSessionState,
    entropy: &dyn Entropy,
) -> CommitPosition {
    let log_generation = EventIdentifier::generate(entropy);
    let authority_id = EventIdentifier::generate(entropy);
    let mut events = encode_frame(&Envelope {
        log_generation,
        seq: NonZeroU64::MIN,
        event_id: EventIdentifier::generate(entropy),
        timestamp: state.created_at,
        event: Event::SessionStarted(SessionStarted {
            id: state.id.clone(),
            created_at: state.created_at,
            origin_workspace_root: state.origin_workspace_root.clone(),
            workspace_root: state.workspace_root.clone(),
            conversation_language: state.conversation_language.clone(),
            preferences: state.preferences.clone(),
            subagent_child: state.subagent_child,
        }),
    })
    .expect("an opening frame");
    let generation_base_bytes = NonZeroU64::new(events.len() as u64).expect("a frame has bytes");

    let mut event_ids = IdentifierSequence::seeded(entropy);
    let replacement = write_state_replacement(
        &mut events,
        state,
        ReplacementWriteOptions {
            log_generation,
            first_seq: NonZeroU64::MIN.saturating_add(1),
            replacement_id: EventIdentifier::generate(entropy),
            event_ids: &mut event_ids,
            timestamp: state.updated_at,
            reason: ReplacementReason::Migration,
        },
    )
    .expect("a state small enough to write down");
    let position = CommitPosition {
        log_generation,
        through_seq: replacement.last_seq,
        through_event_id: replacement.last_event_id,
        through_event_log_bytes: NonZeroU64::new(events.len() as u64).expect("a log has bytes"),
    };

    let watermark = DecodedWatermark {
        session_id: state.id.clone(),
        position,
    }
    .encode()
    .expect("a watermark");
    let checkpoint = encode_checkpoint(&Checkpoint {
        session_id: state.id.clone(),
        log_generation,
        through_seq: position.through_seq,
        through_event_id: position.through_event_id,
        through_event_log_bytes: position.through_event_log_bytes,
        state: state.clone(),
    })
    .expect("a checkpoint");
    let authority = AuthorityMarker {
        session_id: state.id.clone(),
        authority_id,
        source: AuthoritySource::LegacyMigration,
    }
    .encode()
    .expect("an authority marker");
    put(directory, SESSION_LOCK_FILE, "").await;
    put(directory, COMMIT_LOCK_FILE, "").await;
    put(directory, EVENTS_FILE, &events).await;
    put(directory, &watermark_name(log_generation), &watermark).await;
    put(directory, CHECKPOINT_FILE, &checkpoint).await;
    put(directory, AUTHORITY_FILE, &authority).await;

    let log = event_file_stat(directory.handle().as_ref(), EVENTS_FILE)
        .await
        .expect("the log just written");
    let manifest = encode_manifest(&Manifest {
        id: state.id.clone(),
        authority_id,
        log_generation,
        created_at: state.created_at,
        updated_at: state.updated_at,
        origin_workspace_root: state.origin_workspace_root.clone(),
        workspace_root: state.workspace_root.clone(),
        conversation_language: state.conversation_language.clone(),
        history_len: state.history.turns().len() as u64,
        total_input_tokens: state.total_input_tokens,
        total_output_tokens: state.total_output_tokens,
        last_event_seq: position.through_seq,
        event_log_bytes: position.through_event_log_bytes,
        event_log_stat_fingerprint: event_file_stat_fingerprint(&log, position.through_event_log_bytes.get())
            .expect("a fingerprint"),
        generation_base_seq: NonZeroU64::MIN,
        generation_base_bytes,
        checkpoint: Some(ManifestCheckpoint {
            seq: position.through_seq,
            digest: ContentHash::of(checkpoint.as_bytes()),
        }),
        preferences: state.preferences.clone(),
    })
    .expect("a manifest");
    put(directory, MANIFEST_FILE, &manifest).await;
    position
}

async fn put(directory: &PrivateStore, name: &str, contents: &str) {
    let leaf = LeafName::new(name).expect("a plain file name");
    directory
        .replace(&leaf, contents.as_bytes())
        .await
        .expect("the directory took the file");
}
