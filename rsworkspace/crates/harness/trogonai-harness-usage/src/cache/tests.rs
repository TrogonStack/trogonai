use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::PrivateDirHandle;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;
use crate::day::MS_PER_DAY;
use crate::report::{RefreshPeriod, Totals};

const TEST_NOW: UnixMillis = UnixMillis::new(6 * MS_PER_DAY);
const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;

fn one_row(cost: f64) -> Vec<ModelRow> {
    vec![ModelRow {
        model: "anthropic/claude-opus-5.5".to_owned(),
        totals: Totals {
            request_count: 2,
            total_cost: cost,
            ..Totals::default()
        },
    }]
}

fn ms(at: i64) -> UnixMillis {
    UnixMillis::new(at)
}

fn today(day: i64, at: i64, cost: f64) -> Option<Today> {
    Some(Today {
        day: UtcDay::new(day),
        at_ms: ms(at),
        models: one_row(cost),
    })
}

fn finished(day: i64, at: i64, week: f64, month: f64) -> Option<Finished> {
    Some(Finished {
        day: UtcDay::new(day),
        at_ms: ms(at),
        days_7: one_row(week),
        month: one_row(month),
    })
}

fn budget(at: i64, spent: f64) -> Option<Stamped<report::Budget>> {
    Some(Stamped {
        at_ms: ms(at),
        value: report::Budget {
            limit: 100.0,
            spent,
            period: RefreshPeriod::Monthly,
        },
    })
}

struct Home {
    dir: Arc<MemoryPrivateDir>,
    store: PrivateStore,
    clock: FixedClock,
    timer: FixedTimer,
    cancel: CancelToken,
}

impl Home {
    fn new() -> Self {
        let dir = MemoryPrivateDir::new();
        let clock = FixedClock::new();
        Self {
            store: PrivateStore::new(dir.clone() as Arc<dyn PrivateDirHandle>),
            dir,
            timer: FixedTimer::on(clock.clone()),
            clock,
            cancel: CancelToken::new(),
        }
    }

    fn waiting(&self) -> Waiting<'_> {
        Waiting {
            clock: &self.clock,
            timer: &self.timer,
            cancel: &self.cancel,
        }
    }

    fn store(&self, id: &Identity, fetched: Entry, held: Option<&Entry>) -> Result<Entry, StoreError> {
        block_on(store(&self.store, id, &fetched, TEST_NOW, held, self.waiting()))
    }

    fn read(&self, id: &Identity) -> Option<Entry> {
        block_on(read(&self.store, id))
    }

    fn overwrite(&self, id: &Identity, bytes: &[u8]) {
        self.dir
            .dir(Profile::DIR_NAME)
            .and_then(|trogonai| trogonai.dir(DIR_NAME))
            .expect("a store made the cache directory")
            .put_file(
                &format!("{}.json", id.as_str()),
                bytes.to_vec(),
                trogonai_harness_host::Mode::PRIVATE_FILE,
            );
    }
}

#[test]
fn merge_keeps_the_newer_part_of_each_half() {
    let old = Entry {
        today: today(10, 200, 2.0),
        finished: finished(10, 100, 7.0, 30.0),
        budget: budget(200, 5.0),
        ..Entry::default()
    };
    let now = ms(11 * MS_PER_DAY);
    let late = merge(
        &old,
        &Entry {
            today: today(10, 150, 1.0),
            ..Entry::default()
        },
        now,
    );
    assert_eq!(late.today.unwrap().at_ms, ms(200));
    assert_eq!(late.finished.unwrap().days_7[0].totals.total_cost, 7.0);
    let fresh = merge(
        &old,
        &Entry {
            today: today(10, 300, 3.0),
            ..Entry::default()
        },
        now,
    );
    assert_eq!(fresh.today.unwrap().models[0].totals.total_cost, 3.0);
    assert_eq!(fresh.finished.unwrap().day, UtcDay::new(10));
    assert_eq!(fresh.budget.unwrap().value.spent, 5.0);
}

#[test]
fn the_cache_file_round_trips_and_rejects_other_identities() {
    let a = Identity::of(Scope::Member, "r-acct", "r-team");
    let b = Identity::of(Scope::ApiKey, "r-acct", "r-team");
    assert_ne!(a, b);
    assert_eq!(a.as_str().len(), 64);
    let entry = Entry {
        today: today(20737, 1, 1.5),
        budget: Some(Stamped {
            at_ms: ms(1),
            value: report::Budget {
                limit: 31600.0,
                spent: 6596.55,
                period: RefreshPeriod::Monthly,
            },
        }),
        ..Entry::default()
    };
    let bytes = encode(&a, &entry);
    assert!(!String::from_utf8_lossy(&bytes).contains("r-acct"));
    let decoded = decode(&a, &bytes).unwrap();
    assert_eq!(
        decoded.today.as_ref().unwrap().models[0].model,
        "anthropic/claude-opus-5.5"
    );
    assert_eq!(decoded.budget.unwrap().value.period, RefreshPeriod::Monthly);
    assert_eq!(decode(&b, &bytes), None);
    assert_eq!(decode(&a, br#"{"schema_version":2}"#), None);
    assert_eq!(decode(&a, b"garbage"), None);
    let other_schema = String::from_utf8(bytes)
        .unwrap()
        .replace("\"schema_version\":2", "\"schema_version\":3");
    assert_eq!(decode(&a, other_schema.as_bytes()), None);
}

#[test]
fn store_merges_under_the_lock_and_never_regresses_today() {
    let home = Home::new();
    let id = Identity::of(Scope::Member, "r-acct", "r-team");
    home.store(
        &id,
        Entry {
            today: today(5, 500, 5.0),
            finished: finished(5, 500, 7.0, 30.0),
            ..Entry::default()
        },
        None,
    )
    .unwrap();
    let second = home
        .store(
            &id,
            Entry {
                today: today(5, 400, 4.0),
                ..Entry::default()
            },
            None,
        )
        .unwrap();
    assert_eq!(second.today.unwrap().at_ms, ms(500));
    assert_eq!(second.finished.unwrap().day, UtcDay::new(5));
    let again = home.read(&id).unwrap();
    assert_eq!(again.today.unwrap().models[0].totals.total_cost, 5.0);
}

#[test]
fn a_first_store_creates_the_cache_under_the_profile_with_an_owner_only_file() {
    let home = Home::new();
    let id = Identity::of(Scope::ApiKey, "k", "");
    home.store(
        &id,
        Entry {
            today: today(5, 500, 5.0),
            ..Entry::default()
        },
        None,
    )
    .unwrap();
    let cache = home
        .dir
        .dir(Profile::DIR_NAME)
        .and_then(|trogonai| trogonai.dir(DIR_NAME))
        .unwrap();
    assert_eq!(
        cache.mode_of(&format!("{}.json", id.as_str())),
        Some(trogonai_harness_host::Mode::PRIVATE_FILE)
    );
    assert_eq!(
        cache.names(),
        vec![format!("{}.json", id.as_str()), format!("{}.lock", id.as_str())]
    );
}

#[test]
fn a_part_stored_while_the_clock_ran_ahead_yields_to_the_next_fetch() {
    let day: i64 = 20737;
    let at = day * MS_PER_DAY + 3 * HOUR;
    let tomorrow = at + MS_PER_DAY;
    let ahead = Entry {
        today: today(day + 1, tomorrow, 6.0),
        finished: finished(day + 1, tomorrow, 7.0, 30.0),
        budget: budget(tomorrow, 60.0),
        ..Entry::default()
    };
    let fetched = Entry {
        today: today(day, at, 3.0),
        finished: finished(day, at, 70.0, 300.0),
        ..Entry::default()
    };
    let corrected = merge(&ahead, &fetched, ms(at + MINUTE));
    assert_eq!(corrected.today.unwrap().at_ms, ms(at));
    assert_eq!(corrected.finished.unwrap().day, UtcDay::new(day));
    assert_eq!(corrected.budget, None);

    let later = merge(&ahead, &fetched, ms(tomorrow + MINUTE));
    assert_eq!(later.today.unwrap().at_ms, ms(tomorrow));
    assert_eq!(later.finished.unwrap().day, UtcDay::new(day + 1));
    assert_eq!(later.budget.unwrap().value.spent, 60.0);

    let same_day = Entry {
        today: today(day, at + 10 * MINUTE, 4.0),
        finished: finished(day, at + 10 * MINUTE, 7.0, 30.0),
        ..Entry::default()
    };
    let small = merge(
        &same_day,
        &Entry {
            today: today(day, at, 3.0),
            ..Entry::default()
        },
        ms(at + MINUTE),
    );
    assert_eq!(small.today.unwrap().at_ms, ms(at));
    assert_eq!(small.finished.unwrap().days_7[0].totals.total_cost, 7.0);

    let straddling = merge(&fetched, &ahead, ms(at + MINUTE));
    assert_eq!(straddling.finished.unwrap().day, UtcDay::new(day));
    assert_eq!(straddling.today.unwrap().at_ms, ms(tomorrow));
}

#[test]
fn a_store_never_keeps_less_than_the_caller_holds() {
    let home = Home::new();
    let id = Identity::of(Scope::ApiKey, "k", "");
    let first = home
        .store(
            &id,
            Entry {
                finished: finished(5, 500, 7.0, 30.0),
                ..Entry::default()
            },
            None,
        )
        .unwrap();
    home.overwrite(&id, b"garbage");
    let second = home
        .store(
            &id,
            Entry {
                today: today(5, 600, 4.0),
                ..Entry::default()
            },
            Some(&first),
        )
        .unwrap();
    assert_eq!(second.finished_day(), Some(UtcDay::new(5)));
    let kept = home.read(&id).unwrap();
    assert_eq!(kept.finished_day(), Some(UtcDay::new(5)));
    assert_eq!(kept.today.unwrap().at_ms, ms(600));

    let older = encode(
        &id,
        &Entry {
            finished: finished(4, 400, 1.0, 1.0),
            ..Entry::default()
        },
    );
    home.overwrite(&id, &older);
    let third = home
        .store(
            &id,
            Entry {
                today: today(5, 700, 5.0),
                ..Entry::default()
            },
            Some(&second),
        )
        .unwrap();
    assert_eq!(third.finished_day(), Some(UtcDay::new(5)));
}

#[test]
fn store_never_writes_an_entry_its_reader_would_reject() {
    let home = Home::new();
    let id = Identity::of(Scope::ApiKey, "k", "");
    home.store(
        &id,
        Entry {
            finished: finished(5, 500, 7.0, 30.0),
            ..Entry::default()
        },
        None,
    )
    .unwrap();
    let huge = Entry {
        today: Some(Today {
            day: UtcDay::new(5),
            at_ms: ms(600),
            models: vec![ModelRow {
                model: "m".to_owned(),
                totals: Totals {
                    request_count: 1,
                    total_cost: f64::INFINITY,
                    ..Totals::default()
                },
            }],
        }),
        ..Entry::default()
    };
    assert_eq!(home.store(&id, huge.clone(), None), Err(StoreError::Invalid));
    assert_eq!(own(&id, &huge), Err(StoreError::Invalid));
    let kept = home.read(&id).unwrap();
    assert_eq!(kept.finished_day(), Some(UtcDay::new(5)));
    assert_eq!(kept.today, None);
}

#[test]
fn a_store_that_cannot_take_the_lock_reports_the_cache_unavailable() {
    let home = Home::new();
    home.dir.faults().refuse_locks();
    let id = Identity::of(Scope::ApiKey, "k", "");
    assert_eq!(
        home.store(
            &id,
            Entry {
                today: today(5, 500, 5.0),
                ..Entry::default()
            },
            None,
        ),
        Err(StoreError::Unavailable)
    );
}

#[test]
fn reading_never_creates_the_profile_directory() {
    let home = Home::new();
    assert_eq!(home.read(&Identity::of(Scope::ApiKey, "k", "")), None);
    assert!(home.dir.names().is_empty());
}
