//! Public ownership and cancellation contract for pluggable residency policies.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use futures_util::FutureExt;
use trogonai_harness_wasmtime_host::residency::{
    KeepResident, ResidencyAdapter, ResidencyDecision, ResidencyOwner, ResidencyPolicy, ResidencyState, SleepDepth,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    Suspend,
    DropLive,
    DropCode,
    Compile,
    Restore,
}

struct Live(Rc<RefCell<Vec<Event>>>);
impl Drop for Live {
    fn drop(&mut self) {
        self.0.borrow_mut().push(Event::DropLive);
    }
}

struct Code(Rc<RefCell<Vec<Event>>>);
impl Drop for Code {
    fn drop(&mut self) {
        self.0.borrow_mut().push(Event::DropCode);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Receipt(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    Refused,
    Compile,
    Restore,
}

#[derive(Default)]
struct Control {
    events: Rc<RefCell<Vec<Event>>>,
    refuse: Cell<bool>,
    pending: Cell<bool>,
    pending_compile: Cell<bool>,
    pending_restore: Cell<bool>,
    fail_compile: Cell<bool>,
    fail_restore: Cell<bool>,
}

struct Adapter(Rc<Control>);

impl ResidencyAdapter for Adapter {
    type Live = Live;
    type CompiledCode = Code;
    type Suspended = Receipt;
    type Error = Failure;

    async fn suspend(&mut self, _live: &mut Live) -> Result<Receipt, Failure> {
        self.0.events.borrow_mut().push(Event::Suspend);
        if self.0.refuse.get() {
            return Err(Failure::Refused);
        }
        if self.0.pending.get() {
            futures_util::future::pending::<()>().await;
        }
        Ok(Receipt(7))
    }

    async fn compile(&mut self) -> Result<Code, Failure> {
        self.0.events.borrow_mut().push(Event::Compile);
        if self.0.pending_compile.get() {
            futures_util::future::pending::<()>().await;
        }
        if self.0.fail_compile.get() {
            return Err(Failure::Compile);
        }
        Ok(Code(self.0.events.clone()))
    }

    async fn restore(&mut self, _code: &Code, suspended: &Receipt) -> Result<Live, Failure> {
        assert_eq!(suspended, &Receipt(7));
        self.0.events.borrow_mut().push(Event::Restore);
        if self.0.pending_restore.get() {
            futures_util::future::pending::<()>().await;
        }
        if self.0.fail_restore.get() {
            return Err(Failure::Restore);
        }
        Ok(Live(self.0.events.clone()))
    }
}

#[derive(Clone, Copy)]
struct ExplicitPolicy;

impl ResidencyPolicy for ExplicitPolicy {
    type Context = ResidencyDecision;

    fn decide(&self, decision: &ResidencyDecision) -> ResidencyDecision {
        *decision
    }
}

fn owner(control: &Rc<Control>) -> ResidencyOwner<Adapter> {
    ResidencyOwner::new(
        Adapter(control.clone()),
        Code(control.events.clone()),
        Live(control.events.clone()),
    )
}

#[tokio::test]
async fn default_policy_retains_resources_without_calling_the_adapter() {
    assert_eq!(std::mem::size_of::<KeepResident>(), 0);
    let control = Rc::new(Control::default());
    let mut owner = owner(&control);
    assert_eq!(owner.consider_sleep(&()).await, Ok(ResidencyState::Resident));
    assert_eq!(owner.wake().await, Ok(ResidencyState::Resident));
    assert!(control.events.borrow().is_empty());
}

#[tokio::test]
async fn swapped_policy_controls_sleep_depth_and_preserves_the_durable_receipt() {
    for depth in [SleepDepth::Light, SleepDepth::Deep] {
        let control = Rc::new(Control::default());
        let mut owner = owner(&control).with_policy(ExplicitPolicy);
        assert!(control.events.borrow().is_empty());
        let expected = match depth {
            SleepDepth::Light => ResidencyState::LightSleep,
            SleepDepth::Deep => ResidencyState::DeepSleep,
        };
        assert_eq!(
            owner.consider_sleep(&ResidencyDecision::Suspend(depth)).await,
            Ok(expected)
        );
        assert!(owner.live().is_none());
        assert_eq!(owner.suspended(), Some(&Receipt(7)));
        assert_eq!(owner.compiled_code().is_some(), depth == SleepDepth::Light);
        let expected_events = match depth {
            SleepDepth::Light => vec![Event::Suspend, Event::DropLive],
            SleepDepth::Deep => vec![Event::Suspend, Event::DropLive, Event::DropCode],
        };
        assert_eq!(*control.events.borrow(), expected_events);
        let mut owner = owner.with_policy(KeepResident);
        assert_eq!(owner.state(), expected);
        assert_eq!(*control.events.borrow(), expected_events);
        assert_eq!(owner.consider_sleep(&()).await, Ok(expected));
        assert_eq!(owner.wake().await, Ok(ResidencyState::Resident));
        assert!(owner.live().is_some());
        assert!(owner.compiled_code().is_some());
        assert!(owner.suspended().is_none());
        let events = control.events.borrow();
        assert_eq!(events.iter().filter(|&&event| event == Event::Suspend).count(), 1);
        assert_eq!(events.iter().filter(|&&event| event == Event::Restore).count(), 1);
        assert_eq!(
            events.iter().filter(|&&event| event == Event::Compile).count(),
            usize::from(depth == SleepDepth::Deep)
        );
    }
}

#[tokio::test]
async fn refusal_and_cancelled_pending_suspension_retain_live_resources() {
    let control = Rc::new(Control::default());
    let mut owner = owner(&control).with_policy(ExplicitPolicy);
    control.refuse.set(true);
    assert_eq!(
        owner
            .consider_sleep(&ResidencyDecision::Suspend(SleepDepth::Deep))
            .await,
        Err(Failure::Refused)
    );
    assert_eq!(owner.state(), ResidencyState::Resident);
    assert!(owner.live().is_some());
    assert!(owner.compiled_code().is_some());
    assert!(owner.suspended().is_none());
    assert_eq!(*control.events.borrow(), vec![Event::Suspend]);
    control.refuse.set(false);
    control.pending.set(true);
    assert!(
        owner
            .consider_sleep(&ResidencyDecision::Suspend(SleepDepth::Deep))
            .now_or_never()
            .is_none()
    );
    assert_eq!(owner.state(), ResidencyState::Resident);
    assert!(owner.live().is_some());
    assert!(owner.compiled_code().is_some());
    assert_eq!(*control.events.borrow(), vec![Event::Suspend, Event::Suspend]);
}

#[tokio::test]
async fn failed_compile_and_reopen_retain_suspended_work_for_retry() {
    let control = Rc::new(Control::default());
    let mut owner = owner(&control).with_policy(ExplicitPolicy);
    assert_eq!(
        owner
            .consider_sleep(&ResidencyDecision::Suspend(SleepDepth::Deep))
            .await,
        Ok(ResidencyState::DeepSleep)
    );
    control.fail_compile.set(true);
    assert_eq!(owner.wake().await, Err(Failure::Compile));
    assert_eq!(owner.state(), ResidencyState::DeepSleep);
    assert_eq!(owner.suspended(), Some(&Receipt(7)));
    assert!(owner.compiled_code().is_none());
    control.fail_compile.set(false);
    control.fail_restore.set(true);
    assert_eq!(owner.wake().await, Err(Failure::Restore));
    assert_eq!(owner.state(), ResidencyState::LightSleep);
    assert_eq!(owner.suspended(), Some(&Receipt(7)));
    assert!(owner.live().is_none());
    assert!(owner.compiled_code().is_some());
    control.fail_restore.set(false);
    assert_eq!(owner.wake().await, Ok(ResidencyState::Resident));
    assert_eq!(
        control
            .events
            .borrow()
            .iter()
            .filter(|&&event| event == Event::Compile)
            .count(),
        2
    );
}

#[tokio::test]
async fn light_sleep_can_deepen_without_suspending_or_waking_again() {
    let control = Rc::new(Control::default());
    let mut owner = owner(&control).with_policy(ExplicitPolicy);
    assert_eq!(
        owner
            .consider_sleep(&ResidencyDecision::Suspend(SleepDepth::Light))
            .await,
        Ok(ResidencyState::LightSleep)
    );
    assert_eq!(
        owner
            .consider_sleep(&ResidencyDecision::Suspend(SleepDepth::Deep))
            .await,
        Ok(ResidencyState::DeepSleep)
    );
    assert_eq!(owner.suspended(), Some(&Receipt(7)));
    assert_eq!(
        *control.events.borrow(),
        vec![Event::Suspend, Event::DropLive, Event::DropCode]
    );
}

#[tokio::test]
async fn cancelling_pending_compile_or_restore_keeps_the_suspension_receipt() {
    for while_compiling in [true, false] {
        let control = Rc::new(Control::default());
        let mut owner = owner(&control).with_policy(ExplicitPolicy);
        assert_eq!(
            owner
                .consider_sleep(&ResidencyDecision::Suspend(SleepDepth::Deep))
                .await,
            Ok(ResidencyState::DeepSleep)
        );
        control.pending_compile.set(while_compiling);
        control.pending_restore.set(!while_compiling);
        assert!(owner.wake().now_or_never().is_none());
        assert_eq!(
            owner.state(),
            if while_compiling {
                ResidencyState::DeepSleep
            } else {
                ResidencyState::LightSleep
            }
        );
        assert_eq!(owner.suspended(), Some(&Receipt(7)));
        assert!(owner.live().is_none());
        assert_eq!(owner.compiled_code().is_none(), while_compiling);
        control.pending_compile.set(false);
        control.pending_restore.set(false);
        assert_eq!(owner.wake().await, Ok(ResidencyState::Resident));
        assert!(owner.suspended().is_none());
    }
}
