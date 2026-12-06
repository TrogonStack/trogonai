//! Fitting a prompt's images to the destination provider without stalling the
//! connection that is waiting on them.
//!
//! The ACP server polls every prompt, and every frame the client sends while
//! one runs, from one thread. Decoding, shrinking and re-encoding a phone
//! photo takes seconds, and doing that on the polling thread would leave a
//! `session/cancel` unread until it finished. So only the CPU-bound step,
//! [`LoadedTurnImages::admit`], leaves this thread: reading the snapshots
//! stays on the task, since it is the host's async filesystem and cheap, and
//! writing the outcome back stays here too, since the messages it writes into
//! are not this module's to send anywhere.
//!
//! Cancellation is raced rather than threaded through the decoder: the
//! decoder has no cancellation point to offer, and the work it is doing is
//! bounded per image, so a cancelled turn stops waiting at once and the
//! worker finishes on its own with nobody left to read what it made.

use std::sync::{Arc, Mutex};

use futures_util::future::{self, Either};
use trogonai_harness_contracts::provider::VerifiedAttachments;
use trogonai_harness_gateway::{AdmittedTurnImages, LoadedTurnImages};
use trogonai_harness_host::CancelToken;
use trogonai_harness_images::ProviderImageLimits;

/// How fitting a turn's images ended.
#[derive(Debug)]
pub enum AdmissionOutcome {
    /// Every image was admitted, downscaled or withheld.
    Admitted(AdmittedTurnImages),
    /// The turn was cancelled before admission answered.
    Cancelled,
    /// The worker stopped without answering, which only a panic inside the
    /// decoder does.
    WorkerLost,
}

/// Fits `loaded` to `limits` on a worker thread, giving up as soon as
/// `cancel` is.
///
/// A target with no threads, such as the WebAssembly component this crate
/// also builds into, refuses the spawn; the work then runs on the calling
/// task instead, the way it would have without this module.
pub async fn admit_off_thread(
    loaded: LoadedTurnImages,
    limits: ProviderImageLimits,
    cancel: &CancelToken,
) -> AdmissionOutcome {
    if cancel.is_cancelled() {
        return AdmissionOutcome::Cancelled;
    }
    if loaded.is_empty() {
        return AdmissionOutcome::Admitted(loaded.admit(&limits));
    }

    let (sender, receiver) = futures_channel::oneshot::channel();
    run_on_worker(move || {
        // The receiver is gone only when the turn was cancelled, and then
        // nobody is owed what this made.
        let _unread = sender.send(loaded.admit(&limits));
    });

    let cancelled = std::pin::pin!(cancel.cancelled());
    match future::select(receiver, cancelled).await {
        Either::Left((Ok(admitted), _)) => AdmissionOutcome::Admitted(admitted),
        Either::Left((Err(_lost), _)) => AdmissionOutcome::WorkerLost,
        Either::Right(((), _)) => AdmissionOutcome::Cancelled,
    }
}

/// The bytes this session already fitted to a provider, by the attachment
/// they show.
///
/// A conversation keeps showing an image on every turn after the one it was
/// attached to, and fitting a phone photo takes seconds; held here, it is
/// fitted once per set of limits rather than once per turn.
#[derive(Debug, Default)]
pub struct AdmittedImageCache {
    limits: Option<ProviderImageLimits>,
    held: VerifiedAttachments,
}

impl AdmittedImageCache {
    /// Takes out what was fitted to `limits`; bytes fitted to any other
    /// limits are let go of, since they were shaped for another provider.
    pub fn take_for(&mut self, limits: ProviderImageLimits) -> VerifiedAttachments {
        let held = std::mem::take(&mut self.held);
        if self.limits.replace(limits) == Some(limits) {
            held
        } else {
            VerifiedAttachments::none()
        }
    }

    /// Puts back what a turn holds, as fitted to `limits`.
    pub fn keep(&mut self, limits: ProviderImageLimits, held: VerifiedAttachments) {
        self.limits = Some(limits);
        self.held = held;
    }
}

type Work = Box<dyn FnOnce() + Send>;

/// Runs `work` on a fresh thread, or right here when no thread can be had.
///
/// `work` sits in a slot both sides can reach because a refused spawn drops
/// the closure it was given, and this still owes the work a run.
fn run_on_worker(work: impl FnOnce() + Send + 'static) {
    let slot: Arc<Mutex<Option<Work>>> = Arc::new(Mutex::new(Some(Box::new(work))));
    let worker_slot = Arc::clone(&slot);
    let spawned = std::thread::Builder::new()
        .name("trogonai-image-admission".to_owned())
        .spawn(move || run_once(&worker_slot));
    if spawned.is_err() {
        run_once(&slot);
    }
}

fn run_once(slot: &Mutex<Option<Work>>) {
    let work = slot.lock().ok().and_then(|mut slot| slot.take());
    if let Some(work) = work {
        work();
    }
}

#[cfg(test)]
mod tests;
