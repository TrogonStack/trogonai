use super::*;
use std::cell::RefCell;

#[derive(Default)]
struct Recorder {
    preferences: RefCell<Preferences>,
    queued: RefCell<Vec<Notification>>,
    played: RefCell<Vec<Cue>>,
    attention: RefCell<Vec<(TurnId, AttentionKind)>>,
    presented: RefCell<bool>,
}

impl NotificationProvider for Recorder {
    fn configure(&self) -> Result<(), DuplicateHandlerName> {
        Ok(())
    }

    fn set_preferences(&self, preferences: Preferences) {
        *self.preferences.borrow_mut() = preferences;
    }

    fn preferences(&self) -> Preferences {
        *self.preferences.borrow()
    }

    fn max_enabled(&self) -> bool {
        self.preferences.borrow().max
    }

    fn queue(&self, notification: Notification) {
        self.queued.borrow_mut().push(notification);
    }

    fn presentation_finished(&self) {
        *self.presented.borrow_mut() = true;
    }

    fn flush(&self) {
        for notification in self.queued.borrow_mut().drain(..) {
            self.played.borrow_mut().push(notification.cue);
        }
    }

    fn play_cue(&self, cue: Cue) {
        self.played.borrow_mut().push(cue);
    }

    fn play_max_cue(&self, cue: Cue) {
        if self.max_enabled() {
            self.played.borrow_mut().push(cue);
        }
    }

    fn dispatch_attention_required(&self, turn_id: TurnId, kind: AttentionKind) {
        self.attention.borrow_mut().push((turn_id, kind));
    }
}

#[test]
fn nobody_is_interrupted_until_they_have_said_they_want_to_be() {
    let preferences = Preferences::default();

    assert!(!preferences.turn_end);
    assert!(!preferences.attention_required);
    assert!(!preferences.max);
}

#[test]
fn an_interruption_makes_the_ordinary_sound_unless_it_is_given_another() {
    assert_eq!(Notification::new(Kind::TurnEnd).cue, Cue::Success);
    assert_eq!(Cue::default(), Cue::Success);

    let deliberate = Notification {
        kind: Kind::AttentionRequired,
        cue: Cue::Bloom,
    };
    assert_eq!(deliberate.cue, Cue::Bloom);
}

#[test]
fn every_cue_and_kind_keeps_the_name_it_is_written_down_under() {
    assert_eq!(Cue::Error.label(), "error");
    assert_eq!(Cue::Release.label(), "release");
    assert_eq!(Kind::AttentionRequired.label(), "attention_required");
    assert_eq!(Kind::TurnEnd.label(), "turn_end");
}

#[test]
fn a_queued_sound_waits_for_the_screen_before_it_plays() {
    let provider = Recorder::default();
    provider.queue(Notification::new(Kind::TurnEnd));

    assert!(provider.played.borrow().is_empty());

    provider.presentation_finished();
    provider.flush();

    assert_eq!(*provider.played.borrow(), vec![Cue::Success]);
}

#[test]
fn a_direct_cue_stays_silent_until_the_direct_gate_is_open() {
    let provider = Recorder::default();
    provider.play_max_cue(Cue::Click);
    assert!(provider.played.borrow().is_empty());

    provider.set_preferences(Preferences {
        max: true,
        ..Preferences::default()
    });
    provider.play_max_cue(Cue::Click);

    assert_eq!(*provider.played.borrow(), vec![Cue::Click]);
    assert!(provider.max_enabled());
}

#[test]
fn a_turn_that_starts_waiting_says_which_turn_and_what_it_waits_on() {
    let provider = Recorder::default();
    provider.dispatch_attention_required(TurnId::new(7), AttentionKind::Permission);

    assert_eq!(
        *provider.attention.borrow(),
        vec![(TurnId::new(7), AttentionKind::Permission)]
    );
}
