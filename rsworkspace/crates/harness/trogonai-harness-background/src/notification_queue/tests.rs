use std::sync::Mutex;

use trogonai_harness_contracts::{AttentionKind, Invocation, Scope};

use super::{
    Attention, AttentionRequiredHandler, AttentionRequiredInput, Cue, CuePlayer, Kind, Notification, NotificationQueue,
    NotificationSink, PostTurnEndHandler, PostTurnEndInput, Preferences, Ready, TURN_END_HANDLER, TurnEnd,
    TurnPresentationOutcome,
};
use std::sync::Arc;

struct Recording {
    preferences: Preferences,
    queued: Mutex<Vec<Notification>>,
}

impl Recording {
    fn new(preferences: Preferences) -> Arc<Self> {
        Arc::new(Self {
            preferences,
            queued: Mutex::new(Vec::new()),
        })
    }

    fn queued(&self) -> Vec<Notification> {
        self.queued.lock().expect("no test panicked").clone()
    }
}

impl NotificationSink for Recording {
    fn preferences(&self) -> Preferences {
        self.preferences
    }

    fn queue(&self, notification: Notification) {
        self.queued.lock().expect("no test panicked").push(notification);
    }
}

fn everything_on() -> Preferences {
    Preferences {
        turn_end: true,
        attention_required: true,
        max: false,
    }
}

#[test]
fn a_turn_that_ends_while_the_screen_is_still_drawing_is_heard_after_it() {
    let mut queue = NotificationQueue::new();
    queue.set_preferences(everything_on());

    assert!(queue.enabled(Kind::TurnEnd));
    assert!(queue.enabled(Kind::AttentionRequired));

    assert!(!queue.queue(
        Notification {
            kind: Kind::TurnEnd,
            cue: Cue::Error,
        },
        true
    ));
    assert!(queue.queue(Notification::new(Kind::AttentionRequired), true));

    let held = queue.take_ready(true);
    assert_eq!(held.turn_end_error, 0);
    assert_eq!(held.attention_required, 1);
    assert!(queue.presentation_finished());

    let released = queue.take_ready(false);
    assert_eq!(released.turn_end_error, 1);
    assert_eq!(released.turn_end_success, 0);
    assert_eq!(released.attention_required, 0);
    assert!(!queue.presentation_finished());
}

#[test]
fn the_loudest_setting_still_answers_to_the_master_switch() {
    let mut queue = NotificationQueue::new();
    assert!(!queue.max_enabled());

    queue.set_preferences(everything_on());
    assert!(!queue.max_enabled());
    assert!(!queue.preferences().max);

    queue.set_preferences(Preferences {
        max: true,
        ..everything_on()
    });
    assert!(queue.max_enabled());
    assert!(queue.preferences().max);

    queue.set_preferences(Preferences {
        turn_end: false,
        attention_required: false,
        max: true,
    });
    assert!(!queue.max_enabled());
    assert!(!queue.sound_enabled());
}

#[test]
fn only_the_session_a_person_is_sitting_in_front_of_makes_a_sound() {
    let sink = Recording::new(everything_on());
    let turn_end = TurnEnd::new(Arc::clone(&sink) as Arc<dyn NotificationSink>);
    let attention = Attention::new(Arc::clone(&sink) as Arc<dyn NotificationSink>);

    futures_executor::block_on(async {
        for scope in [Scope::ask("/tmp/workspace"), Scope::acp("/tmp/workspace")] {
            turn_end
                .run(PostTurnEndInput {
                    invocation: Invocation::new(scope.clone()),
                    outcome: TurnPresentationOutcome::Completed,
                    provider_disposition: None,
                })
                .await
                .expect("observing a turn never fails");
            attention
                .run(AttentionRequiredInput {
                    invocation: Invocation::new(scope),
                    kind: AttentionKind::Permission,
                })
                .await
                .expect("observing a wait never fails");
        }
        assert!(sink.queued().is_empty());

        turn_end
            .run(PostTurnEndInput {
                invocation: Invocation::new(Scope::interactive("/tmp/workspace")),
                outcome: TurnPresentationOutcome::Completed,
                provider_disposition: None,
            })
            .await
            .expect("observing a turn never fails");
        attention
            .run(AttentionRequiredInput {
                invocation: Invocation::new(Scope::interactive("/tmp/workspace")),
                kind: AttentionKind::Question,
            })
            .await
            .expect("observing a wait never fails");
    });

    assert_eq!(
        sink.queued(),
        vec![
            Notification::new(Kind::TurnEnd),
            Notification::new(Kind::AttentionRequired),
        ]
    );
}

#[test]
fn a_turn_somebody_stopped_makes_no_sound_of_its_own() {
    let sink = Recording::new(everything_on());
    let turn_end = TurnEnd::new(Arc::clone(&sink) as Arc<dyn NotificationSink>);

    futures_executor::block_on(async {
        for outcome in [
            TurnPresentationOutcome::Interrupted,
            TurnPresentationOutcome::Paused,
            TurnPresentationOutcome::Failed,
        ] {
            turn_end
                .run(PostTurnEndInput {
                    invocation: Invocation::new(Scope::interactive("/tmp/workspace")),
                    outcome,
                    provider_disposition: None,
                })
                .await
                .expect("observing a turn never fails");
        }
    });

    assert_eq!(
        sink.queued(),
        vec![Notification {
            kind: Kind::TurnEnd,
            cue: Cue::Error,
        }]
    );
}

#[test]
fn an_interruption_nobody_agreed_to_is_never_queued() {
    let sink = Recording::new(Preferences::default());
    let turn_end = TurnEnd::new(Arc::clone(&sink) as Arc<dyn NotificationSink>);
    let attention = Attention::new(Arc::clone(&sink) as Arc<dyn NotificationSink>);
    assert_eq!(turn_end.name.as_str(), TURN_END_HANDLER);

    futures_executor::block_on(async {
        turn_end
            .run(PostTurnEndInput {
                invocation: Invocation::new(Scope::interactive("/tmp/workspace")),
                outcome: TurnPresentationOutcome::Completed,
                provider_disposition: None,
            })
            .await
            .expect("observing a turn never fails");
        attention
            .run(AttentionRequiredInput {
                invocation: Invocation::new(Scope::interactive("/tmp/workspace")),
                kind: AttentionKind::RouteRecovery,
            })
            .await
            .expect("observing a wait never fails");
    });

    assert!(sink.queued().is_empty());
}

#[test]
fn more_sounds_than_a_person_could_hear_never_wrap_around() {
    let owed = Ready {
        turn_end_success: usize::MAX,
        turn_end_error: 1,
        attention_required: 1,
    };
    assert_eq!(owed.total(), usize::MAX);
    assert!(!owed.is_empty());
    assert!(Ready::default().is_empty());
}

struct Played {
    cues: Mutex<Vec<Cue>>,
    attention_cues: Mutex<Vec<Cue>>,
}

impl Played {
    fn new() -> Self {
        Self {
            cues: Mutex::new(Vec::new()),
            attention_cues: Mutex::new(Vec::new()),
        }
    }

    fn cues(&self) -> Vec<Cue> {
        self.cues.lock().expect("no test panicked").clone()
    }

    fn attention_cues(&self) -> Vec<Cue> {
        self.attention_cues.lock().expect("no test panicked").clone()
    }
}

impl CuePlayer for Played {
    fn play(&self, cue: Cue) {
        self.cues.lock().expect("no test panicked").push(cue);
    }

    fn play_attention(&self, cue: Cue) {
        self.attention_cues.lock().expect("no test panicked").push(cue);
    }
}

fn sound_on() -> Preferences {
    Preferences {
        turn_end: true,
        attention_required: true,
        max: false,
    }
}

#[test]
fn a_person_waiting_on_a_question_hears_about_it_before_a_finished_turn() {
    let owed = Ready {
        turn_end_success: 1,
        turn_end_error: 1,
        attention_required: 1,
    };
    let player = Played::new();

    owed.deliver(&player);

    assert_eq!(player.attention_cues(), vec![Cue::Success]);
    assert_eq!(player.cues(), vec![Cue::Success, Cue::Error]);
}

#[test]
fn a_turn_that_ended_mid_draw_is_heard_on_the_next_pass_rather_than_dropped() {
    let mut queue = NotificationQueue::new();
    queue.set_preferences(sound_on());
    queue.queue(Notification::new(Kind::TurnEnd), true);
    let player = Played::new();

    assert_eq!(queue.flush(&player, true), 0);
    assert!(player.cues().is_empty());

    assert_eq!(queue.flush(&player, false), 1);
    assert_eq!(player.cues(), vec![Cue::Success]);
}

#[test]
fn flushing_an_empty_queue_makes_no_sound() {
    let mut queue = NotificationQueue::new();
    let player = Played::new();

    assert_eq!(queue.flush(&player, false), 0);
    assert!(player.cues().is_empty());
}

#[test]
fn a_direct_cue_needs_only_the_master_switch() {
    let mut queue = NotificationQueue::new();
    let player = Played::new();

    queue.play_cue(&player, Cue::Press);
    assert!(player.cues().is_empty());

    queue.set_preferences(sound_on());
    queue.play_cue(&player, Cue::Press);
    assert_eq!(player.cues(), vec![Cue::Press]);
}

#[test]
fn a_max_only_cue_is_silent_until_both_gates_are_open() {
    let mut queue = NotificationQueue::new();
    let player = Played::new();

    queue.set_preferences(Preferences {
        turn_end: false,
        attention_required: false,
        max: true,
    });
    queue.play_max_cue(&player, Cue::Bloom);
    assert!(player.cues().is_empty());

    queue.set_preferences(Preferences {
        turn_end: true,
        attention_required: true,
        max: true,
    });
    queue.play_max_cue(&player, Cue::Bloom);
    assert_eq!(player.cues(), vec![Cue::Bloom]);
}
