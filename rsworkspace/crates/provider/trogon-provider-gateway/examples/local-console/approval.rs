//! A browser's short-lived request for the local operator to hand it a connection.
use super::*;

pub(super) struct Request {
    id: String,
    pub(super) revision: u64,
    deadline: Instant,
}

impl Request {
    pub fn issue(pending: &mut Option<Self>, revision: u64) -> &str {
        let now = Instant::now();
        if pending
            .as_ref()
            .is_some_and(|p| p.revision != revision || p.deadline <= now)
        {
            *pending = None;
        }
        &pending
            .get_or_insert_with(|| {
                let mut bytes = [0; 12];
                OsRng.fill_bytes(&mut bytes);
                Self {
                    id: hex::encode(bytes),
                    revision,
                    deadline: now + Duration::from_secs(300),
                }
            })
            .id
    }

    pub fn take(pending: &mut Option<Self>, id: &str) -> Option<Self> {
        if pending.as_ref()?.id != id {
            return None;
        }
        pending.take().filter(|p| p.deadline > Instant::now())
    }
}

#[test]
fn operator_requests_are_short_lived_single_use_and_pinned_to_history() {
    let mut pending = None;
    let first = Request::issue(&mut pending, 1).to_owned();
    assert_eq!(first.len(), 24);
    assert_eq!(Request::issue(&mut pending, 1), first);
    assert!(Request::take(&mut pending, "unknown").is_none());
    let second = Request::issue(&mut pending, 2).to_owned();
    assert_ne!(first, second);
    assert!(Request::take(&mut pending, &first).is_none());
    pending.as_mut().unwrap().deadline = Instant::now();
    assert!(Request::take(&mut pending, &second).is_none());
    let third = Request::issue(&mut pending, 2).to_owned();
    assert_ne!(second, third);
    assert_eq!(Request::take(&mut pending, &third).unwrap().revision, 2);
    assert!(Request::take(&mut pending, &third).is_none());
}
