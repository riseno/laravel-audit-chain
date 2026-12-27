//! Verifying a chain: each event's hash recomputed from its fields, each link to the one before,
//! no place missing, and the head where the chain ends.

use std::collections::HashMap;

use laravel::str::Uuid;
use serde::Serialize;

use crate::chain::anchor;
use crate::chain::hash::{GENESIS, hash};
use crate::models::event::EventRow;
use crate::models::head::HeadRow;
use crate::{Anchor, AuditEvent, Head};

/// How many events a batch of the walk reads.
const BATCH: u64 = 1_000;

/// The most problems a verification lists: a chain rewritten from the start has one at every row.
pub(crate) const MAX_PROBLEMS: usize = 100;

/// What [`Chain::verify`](crate::Chain::verify) found.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// let report = laravel_audit_chain::Chain::current().verify().await?;
/// if !report.is_intact() {
///     // alert someone: report.problems says where
/// }
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Verification {
    /// The chain: `0` for the application's, else its organization's ID.
    pub organization_id: i64,
    /// The events walked, from seq 1 to the head's.
    pub checked: u64,
    /// Imported events that `audit:backfill` hasn't chained yet, which aren't a problem.
    pub unchained: u64,
    /// The head the walk ran to, `None` for a chain that has none.
    pub head: Option<Head>,
    /// The latest anchor, the one with the highest seq: `None` without an anchor disk or before
    /// the chain's first anchor. The chain was checked against every anchor up to its head.
    pub anchor: Option<Anchor>,
    /// What's wrong, in chain order, the first 100.
    pub problems: Vec<Problem>,
}

impl Verification {
    /// Whether the chain has no problems.
    #[must_use]
    pub fn is_intact(&self) -> bool {
        self.problems.is_empty()
    }
}

/// Something wrong with a chain, as [`Verification::problems`] lists them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "problem", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Problem {
    /// The chain has `events` but no head row.
    HeadMissing { events: u64 },
    /// No event has the places `from` to `to`, up to the head's: rows were deleted, or the tail
    /// was cut.
    Missing { from: i64, to: i64 },
    /// The event's `prev_hash` isn't the hash of the event before it.
    BrokenLink { seq: i64, id: Uuid },
    /// The event's stored hash isn't its fields': it was changed.
    Altered { seq: i64, id: Uuid },
    /// The head names a place and hash the chain doesn't end with: its tail was cut or changed.
    HeadMismatch { seq: i64, hash: String },
    /// Events are chained past the head: the head was set back, or rows were added after it.
    PastHead { last: i64, head: i64 },
    /// An anchor's hash isn't the chain's at its place, or its file names another place or chain
    /// than its content: the chain was rewritten, or the anchor forged.
    AnchorMismatch {
        seq: i64,
        anchored: String,
        found: Option<String>,
    },
    /// The latest anchor is past the head: the chain was cut and its head set back.
    BehindAnchor { head: i64, anchored: i64 },
    /// An event is chained at a place before the first, 1: it was added there.
    BeforeFirst { seq: i64, id: Uuid },
}

impl std::fmt::Display for Problem {
    /// A line for a command's output, such as `seq 7 (..): its hash isn't its fields'`.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HeadMissing { events } => write!(
                formatter,
                "the chain has {} and no head row",
                crate::console::count(*events, "event")
            ),
            Self::Missing { from, to } if from == to => write!(formatter, "seq {from} is missing"),
            Self::Missing { from, to } => write!(formatter, "seqs {from} to {to} are missing"),
            Self::BrokenLink { seq, id } => write!(
                formatter,
                "seq {seq} ({id}): its prev_hash isn't the hash of the event before it"
            ),
            Self::Altered { seq, id } => {
                write!(formatter, "seq {seq} ({id}): its hash isn't its fields'")
            }
            Self::HeadMismatch { seq, hash } => write!(
                formatter,
                "the head names seq {seq} and hash {hash}, where the chain doesn't end"
            ),
            Self::PastHead { last, head } => write!(
                formatter,
                "events are chained to seq {last}, past the head's {head}"
            ),
            Self::AnchorMismatch {
                seq,
                anchored,
                found,
            } => write!(
                formatter,
                "the anchor at seq {seq} has hash {anchored}, the chain {}",
                found.as_deref().unwrap_or("no event there")
            ),
            Self::BehindAnchor { head, anchored } => write!(
                formatter,
                "the head is at seq {head}, behind the anchor at seq {anchored}"
            ),
            Self::BeforeFirst { seq, id } => write!(
                formatter,
                "seq {seq} ({id}): it's chained before the first place, 1"
            ),
        }
    }
}

/// Verifies chain `organization_id` on the current connection.
///
/// It reads the head first and walks to the head's place, so events appended meanwhile wait for
/// the next run, and it needs no snapshot: an append commits its event and its head together.
/// With an anchor disk, the latest anchor's seq must be the head's or before it, and each anchor
/// up to the head must have the chain's hash at its seq: a rewrite anchored since doesn't match the
/// anchors before it.
pub(crate) async fn verify(organization_id: i64) -> laravel::Result<Verification> {
    let in_chain = || EventRow::query().filter(EventRow::organization_id.eq(organization_id));
    let read_head = async || -> laravel::Result<Option<Head>> {
        Ok(HeadRow::query()
            .filter(HeadRow::organization_id.eq(organization_id))
            .first()
            .await?
            .map(Head::from))
    };
    let mut head = read_head().await?;
    let unchained = in_chain().filter(EventRow::seq.is_null()).count().await?;
    let mut walk = Walk::default();
    if head.is_none() {
        let events = in_chain()
            .filter(EventRow::seq.is_not_null())
            .count()
            .await?;
        // An append commits its event and its head together, so events with no head after them
        // are a deleted head's, not those of a chain started since the head was read.
        if events > 0 {
            head = read_head().await?;
            if head.is_none() {
                walk.problem(Problem::HeadMissing { events });
            }
        }
    }
    // From the lowest seq any row has, so a row forged before seq 1 is walked too...
    let mut after = None;
    loop {
        let mut batch = in_chain().filter(EventRow::seq.is_not_null());
        if let Some(after) = after {
            batch = batch.filter(EventRow::seq.gt(after));
        }
        if let Some(head) = &head {
            batch = batch.filter(EventRow::seq.le(head.seq));
        }
        let rows = batch.order_by(EventRow::seq).limit(BATCH).get().await?;
        let Some(last) = rows.last().and_then(|row| row.seq) else {
            break;
        };
        after = Some(last);
        for row in rows {
            walk.step(&AuditEvent::from(row))?;
        }
    }
    walk.finish(head.as_ref());
    // Rows past the head committed with a head past them, and an anchor names a head the chain
    // had, so neither is past a fresh read of the head but by tampering...
    let mut anchors = anchor::anchors(organization_id).await?;
    let last = in_chain().max(EventRow::seq).await?.flatten();
    let now = HeadRow::query()
        .filter(HeadRow::organization_id.eq(organization_id))
        .value(HeadRow::seq)
        .await?
        .or(head.as_ref().map(|head| head.seq));
    if let (Some(last), Some(now)) = (last, now)
        && last > now
    {
        walk.problem(Problem::PastHead { last, head: now });
    }
    let now = now.unwrap_or(0);
    if let Some((anchored, _)) = anchors.last()
        && *anchored > now
    {
        walk.problem(Problem::BehindAnchor {
            head: now,
            anchored: *anchored,
        });
    }
    // ..and a rewrite that recomputed every hash and the head still differs from every anchor
    // before it, the latest written since included.
    let anchored: Vec<&(i64, Anchor)> = anchors.iter().filter(|(seq, _)| *seq <= now).collect();
    let mut found = HashMap::new();
    for some in anchored.chunks(BATCH as usize) {
        let rows = in_chain()
            .filter(EventRow::seq.is_in(some.iter().map(|(seq, _)| *seq)))
            .get()
            .await?;
        found.extend(
            rows.into_iter()
                .filter_map(|row| Some((row.seq?, row.hash))),
        );
    }
    for (seq, anchor) in anchored {
        let found = found.get(seq).cloned().flatten();
        let named = (anchor.organization_id, anchor.seq) == (organization_id, *seq);
        if !named || found.as_deref() != Some(anchor.hash.as_str()) {
            walk.problem(Problem::AnchorMismatch {
                seq: *seq,
                anchored: anchor.hash.clone(),
                found,
            });
        }
    }
    Ok(Verification {
        organization_id,
        checked: walk.checked,
        unchained,
        head,
        anchor: anchors.pop().map(|(_, anchor)| anchor),
        problems: walk.problems,
    })
}

/// The walk along a chain's events, in seq order.
#[derive(Debug)]
pub(crate) struct Walk {
    /// The place the next event should have.
    next: i64,
    /// The hash the next event should link to.
    prev: String,
    pub(crate) checked: u64,
    pub(crate) problems: Vec<Problem>,
}

impl Default for Walk {
    fn default() -> Self {
        Self {
            next: 1,
            prev: GENESIS.to_owned(),
            checked: 0,
            problems: Vec::new(),
        }
    }
}

impl Walk {
    pub(crate) fn problem(&mut self, problem: Problem) {
        if self.problems.len() < MAX_PROBLEMS {
            self.problems.push(problem);
        }
    }

    /// Checks `event`, the next chained one in seq order.
    pub(crate) fn step(&mut self, event: &AuditEvent) -> laravel::Result<()> {
        let seq = event.seq.expect("a chained event");
        if seq < 1 {
            self.problem(Problem::BeforeFirst { seq, id: event.id });
            return Ok(());
        }
        if seq > self.next {
            self.problem(Problem::Missing {
                from: self.next,
                to: seq - 1,
            });
        }
        if event.prev_hash.as_deref() != Some(self.prev.as_str()) {
            self.problem(Problem::BrokenLink { seq, id: event.id });
        }
        if event.hash.as_deref() != Some(hash(event)?.as_str()) {
            self.problem(Problem::Altered { seq, id: event.id });
        }
        self.prev = event.hash.clone().unwrap_or_default();
        self.next = seq + 1;
        self.checked += 1;
        Ok(())
    }

    /// Checks that the chain ends where `head` says.
    pub(crate) fn finish(&mut self, head: Option<&Head>) {
        let Some(head) = head else {
            return;
        };
        if self.next <= head.seq {
            self.problem(Problem::Missing {
                from: self.next,
                to: head.seq,
            });
        }
        if self.next - 1 != head.seq || self.prev != head.hash {
            self.problem(Problem::HeadMismatch {
                seq: head.seq,
                hash: head.hash.clone(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A chain of `n` events, each linked and hashed.
    fn chain(n: i64) -> Vec<AuditEvent> {
        let mut prev = GENESIS.to_owned();
        (1..=n)
            .map(|seq| {
                let mut event = AuditEvent {
                    id: laravel::str::uuid7(),
                    organization_id: 0,
                    seq: Some(seq),
                    action: "document.signed".into(),
                    actor_type: Some("user".into()),
                    actor_id: Some(seq.to_string()),
                    actor_name: None,
                    subject_type: None,
                    subject_id: None,
                    from_state: None,
                    to_state: None,
                    details: Some(json!({ "n": seq })),
                    prev_hash: Some(prev.clone()),
                    hash: None,
                    created_at: "2027-01-04T09:00:00Z".parse().unwrap(),
                };
                event.hash = Some(hash(&event).unwrap());
                prev = event.hash.clone().unwrap();
                event
            })
            .collect()
    }

    fn head(events: &[AuditEvent]) -> Head {
        let last = events.last();
        Head {
            organization_id: 0,
            seq: last.and_then(|event| event.seq).unwrap_or(0),
            hash: last
                .and_then(|event| event.hash.clone())
                .unwrap_or_else(|| GENESIS.to_owned()),
            last_event_id: last.map(|event| event.id),
            updated_at: "2027-01-04T09:00:00Z".parse().unwrap(),
        }
    }

    fn walk(events: &[AuditEvent], head: Option<&Head>) -> Vec<Problem> {
        let mut walk = Walk::default();
        for event in events {
            walk.step(event).unwrap();
        }
        walk.finish(head);
        walk.problems
    }

    #[test]
    fn an_intact_chain_has_no_problems() {
        let events = chain(5);
        assert_eq!(walk(&events, Some(&head(&events))), []);
        assert_eq!(walk(&[], Some(&head(&[]))), []);
    }

    #[test]
    fn a_changed_event_is_altered() {
        let mut events = chain(5);
        events[2].action = "document.voided".into();
        let head = head(&events);
        assert_eq!(
            walk(&events, Some(&head)),
            [Problem::Altered {
                seq: 3,
                id: events[2].id
            }]
        );
    }

    #[test]
    fn a_recomputed_hash_breaks_the_next_link() {
        let mut events = chain(5);
        events[2].details = Some(json!({ "n": 99 }));
        events[2].hash = Some(hash(&events[2]).unwrap());
        assert_eq!(
            walk(&events, None),
            [Problem::BrokenLink {
                seq: 4,
                id: events[3].id
            }]
        );
    }

    #[test]
    fn a_recomputed_last_hash_misses_the_head() {
        let mut events = chain(3);
        let head = head(&events);
        events[2].details = Some(json!({ "n": 99 }));
        events[2].hash = Some(hash(&events[2]).unwrap());
        assert_eq!(
            walk(&events, Some(&head)),
            [Problem::HeadMismatch {
                seq: 3,
                hash: head.hash.clone()
            }]
        );
    }

    #[test]
    fn swapped_events_are_altered() {
        let mut events = chain(4);
        let (second, third) = (events[1].id, events[2].id);
        events.swap(1, 2);
        events[1].seq = Some(2);
        events[2].seq = Some(3);
        let problems = walk(&events, None);
        assert!(
            problems.contains(&Problem::Altered { seq: 2, id: third }),
            "{problems:?}"
        );
        assert!(
            problems.contains(&Problem::Altered { seq: 3, id: second }),
            "{problems:?}"
        );
    }

    #[test]
    fn a_deleted_event_leaves_a_gap_and_a_broken_link() {
        let mut events = chain(5);
        let head = head(&events);
        events.remove(2);
        assert_eq!(
            walk(&events, Some(&head)),
            [
                Problem::Missing { from: 3, to: 3 },
                Problem::BrokenLink {
                    seq: 4,
                    id: events[2].id
                },
            ]
        );
    }

    #[test]
    fn cut_first_events_leave_a_gap_from_the_start() {
        let mut events = chain(4);
        let head = head(&events);
        events.drain(..2);
        assert_eq!(
            walk(&events, Some(&head)),
            [
                Problem::Missing { from: 1, to: 2 },
                Problem::BrokenLink {
                    seq: 3,
                    id: events[0].id
                },
            ]
        );
    }

    #[test]
    fn an_event_before_the_first_place_is_reported_and_skipped() {
        let mut events = chain(2);
        let head = head(&events);
        let mut forged = events[0].clone();
        forged.id = laravel::str::uuid7();
        forged.seq = Some(-1);
        events.insert(0, forged.clone());
        assert_eq!(
            walk(&events, Some(&head)),
            [Problem::BeforeFirst {
                seq: -1,
                id: forged.id
            }]
        );
    }

    #[test]
    fn a_cut_tail_misses_the_head() {
        let events = chain(5);
        let head = head(&events);
        assert_eq!(
            walk(&events[..3], Some(&head)),
            [
                Problem::Missing { from: 4, to: 5 },
                Problem::HeadMismatch {
                    seq: 5,
                    hash: head.hash.clone()
                },
            ]
        );
    }

    #[test]
    fn lists_a_hundred_problems_at_most() {
        let mut events = chain(150);
        for event in &mut events {
            event.action = "rewritten".into();
        }
        assert_eq!(walk(&events, None).len(), MAX_PROBLEMS);
    }
}
