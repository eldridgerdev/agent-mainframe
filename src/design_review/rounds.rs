//! Round two: when a changes-requested round is followed by a new one, how
//! its items carry over, and what the delta agenda shows. Pure: the room
//! persists what these functions decide
//! (`docs/development/features/design-review.md`).

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};

use super::agenda::ItemState;
use crate::design_packet::detectors::paths_intersect;

/// How a carried item arrived in the new round, stored in
/// `design_review_items.carried_as`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CarriedAs {
    /// Accepted before and kept accepted: hidden behind the delta agenda's
    /// summary row.
    Accepted,
    /// Accepted before, but a file it names changed since: pending again.
    Reopened,
}

impl CarriedAs {
    pub fn as_str(self) -> &'static str {
        match self {
            CarriedAs::Accepted => "accepted",
            CarriedAs::Reopened => "reopened",
        }
    }

    pub fn parse(text: Option<&str>) -> Option<Self> {
        match text? {
            "accepted" => Some(CarriedAs::Accepted),
            "reopened" => Some(CarriedAs::Reopened),
            _ => None,
        }
    }
}

/// Parse a stored time: `now_timestamp`'s `%Y-%m-%d %H:%M:%S%.3f` (UTC) or
/// RFC3339. `None` when it is neither.
pub fn parse_timestamp(text: &str) -> Option<DateTime<Utc>> {
    if let Ok(naive) = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f") {
        return Some(Utc.from_utc_datetime(&naive));
    }
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// Whether any of `times` is at or after `finished_at` (timestamps have
/// millisecond resolution, so a reply stored in the finishing millisecond
/// still came after the finish). An unparseable
/// time never counts, and without a parseable `finished_at` nothing does.
pub fn any_after<'a>(finished_at: &str, times: impl IntoIterator<Item = &'a str>) -> bool {
    let Some(finished) = parse_timestamp(finished_at) else {
        return false;
    };
    times
        .into_iter()
        .filter_map(parse_timestamp)
        .any(|at| at >= finished)
}

/// Whether the diff differs from the round's. A snapshot without a
/// fingerprint (git could not answer) is never a change.
pub fn fingerprint_changed(previous: Option<&str>, current: Option<&str>) -> bool {
    current.is_some() && current != previous
}

/// The state a carried item starts in, and how it arrived. `changed_since` is
/// the files that differ from the previous round's head; `None` means unknown,
/// which keeps accepted items accepted.
pub fn carry_state(
    state: ItemState,
    paths: &[String],
    changed_since: Option<&[String]>,
) -> (ItemState, Option<CarriedAs>) {
    match state {
        ItemState::Accepted => {
            let changed = changed_since.is_some_and(|changed| {
                paths
                    .iter()
                    .any(|p| changed.iter().any(|c| paths_intersect(p, c)))
            });
            if changed {
                (ItemState::Pending, Some(CarriedAs::Reopened))
            } else {
                (ItemState::Accepted, Some(CarriedAs::Accepted))
            }
        }
        other => (other, None),
    }
}

/// What the header counts since the previous round.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RoundDelta {
    pub new: usize,
    pub reopened: usize,
    pub replied: usize,
}

impl RoundDelta {
    /// `(since round 1: 2 new, 1 reopened, 3 replied)` for round 2.
    pub fn header(&self, round: i64) -> String {
        format!(
            "(since round {}: {} new, {} reopened, {} replied)",
            round - 1,
            self.new,
            self.reopened,
            self.replied
        )
    }
}

/// One item of the round, reduced to what the counts need.
pub struct DeltaItem<'a> {
    pub id: &'a str,
    pub carried_from: Option<&'a str>,
    pub carried_as: Option<&'a str>,
    pub retired: bool,
}

/// The counts for round `round` (>= 2). `replied_items` are the ids of items,
/// in this round or the previous one, with a developer reply since the
/// previous round finished. Retired items count toward nothing, so the
/// header agrees with the rows it sits over.
pub fn round_delta(items: &[DeltaItem], replied_items: &[&str]) -> RoundDelta {
    let mut delta = RoundDelta::default();
    let live = || items.iter().filter(|i| !i.retired);
    for item in live() {
        match item.carried_from {
            None => delta.new += 1,
            Some(_) => {
                if CarriedAs::parse(item.carried_as) == Some(CarriedAs::Reopened) {
                    delta.reopened += 1;
                }
            }
        }
    }
    delta.replied = live()
        .filter(|item| {
            replied_items.contains(&item.id)
                || item
                    .carried_from
                    .is_some_and(|from| replied_items.contains(&from))
        })
        .count();
    delta
}

/// Whether the delta agenda hides an item: round two or later, it arrived
/// accepted, and the reviewer has not asked to see those.
pub fn hidden_in_delta(
    round: i64,
    carried_as: Option<&str>,
    state: ItemState,
    show_accepted: bool,
) -> bool {
    round >= 2 && !show_accepted && arrived_accepted(carried_as, state)
}

/// Carried in accepted and still accepted. Accepted takes no reviewer action
/// (`agenda::transition`), so today such an item never leaves that state;
/// the state check keeps any future path that reopens it from hiding it.
pub fn arrived_accepted(carried_as: Option<&str>, state: ItemState) -> bool {
    CarriedAs::parse(carried_as) == Some(CarriedAs::Accepted) && state == ItemState::Accepted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn accepted_stays_accepted_unless_its_files_changed() {
        let changed = paths(&["src/a.rs"]);
        assert_eq!(
            carry_state(ItemState::Accepted, &paths(&["src/a.rs"]), Some(&changed)),
            (ItemState::Pending, Some(CarriedAs::Reopened))
        );
        assert_eq!(
            carry_state(ItemState::Accepted, &paths(&["src/b.rs"]), Some(&changed)),
            (ItemState::Accepted, Some(CarriedAs::Accepted))
        );
        assert_eq!(
            carry_state(ItemState::Accepted, &paths(&["src"]), Some(&changed)),
            (ItemState::Pending, Some(CarriedAs::Reopened)),
            "a directory contains the changed file"
        );
        assert_eq!(
            carry_state(ItemState::Accepted, &paths(&["src/a.rs"]), None),
            (ItemState::Accepted, Some(CarriedAs::Accepted)),
            "unknown changes keep it accepted"
        );
        assert_eq!(
            carry_state(ItemState::Accepted, &[], Some(&changed)),
            (ItemState::Accepted, Some(CarriedAs::Accepted)),
            "no paths, nothing to compare"
        );
    }

    #[test]
    fn other_states_carry_unchanged() {
        for state in [
            ItemState::Pending,
            ItemState::ReReview,
            ItemState::ChangeRequested,
            ItemState::QuestionOpen,
        ] {
            assert_eq!(
                carry_state(state, &paths(&["a"]), Some(&paths(&["a"]))),
                (state, None)
            );
        }
    }

    #[test]
    fn timestamps_parse_in_both_formats() {
        let a = parse_timestamp("2026-11-13 10:00:00.250").unwrap();
        let b = parse_timestamp("2026-11-13T10:00:00Z").unwrap();
        let c = parse_timestamp("2026-11-13 10:00:01").unwrap();
        assert!(a > b && c > a);
        assert!(parse_timestamp("yesterday").is_none());
    }

    #[test]
    fn replies_count_only_from_the_finish_on() {
        let finished = "2026-11-13 10:00:00.000";
        assert!(any_after(finished, ["2026-11-13 10:00:00.001"]));
        assert!(any_after(finished, ["2026-11-13T10:00:05Z"]));
        assert!(any_after(finished, ["2026-11-13 10:00:00.000"]));
        assert!(!any_after(finished, ["2026-11-13 09:59:59.999", "junk"]));
        assert!(!any_after("junk", ["2026-11-13 10:00:00.001"]));
    }

    #[test]
    fn a_missing_fingerprint_is_not_a_change() {
        assert!(fingerprint_changed(Some("a"), Some("b")));
        assert!(fingerprint_changed(None, Some("b")));
        assert!(!fingerprint_changed(Some("a"), Some("a")));
        assert!(!fingerprint_changed(Some("a"), None));
    }

    #[test]
    fn delta_counts_new_reopened_and_replied() {
        let items = [
            DeltaItem {
                id: "n",
                carried_from: None,
                carried_as: None,
                retired: false,
            },
            DeltaItem {
                id: "r",
                carried_from: Some("old-r"),
                carried_as: Some("reopened"),
                retired: false,
            },
            DeltaItem {
                id: "c",
                carried_from: Some("old-c"),
                carried_as: None,
                retired: false,
            },
            DeltaItem {
                id: "gone",
                carried_from: None,
                carried_as: None,
                retired: true,
            },
        ];
        // "gone" retired: its reply does not count.
        let delta = round_delta(&items, &["old-c", "n", "gone"]);
        assert_eq!(
            delta,
            RoundDelta {
                new: 1,
                reopened: 1,
                replied: 2
            }
        );
        assert_eq!(
            delta.header(2),
            "(since round 1: 1 new, 1 reopened, 2 replied)"
        );
    }

    #[test]
    fn only_items_that_arrived_accepted_hide_and_only_after_round_one() {
        let accepted = ItemState::Accepted;
        assert!(hidden_in_delta(2, Some("accepted"), accepted, false));
        assert!(!hidden_in_delta(2, Some("accepted"), accepted, true));
        assert!(!hidden_in_delta(2, Some("reopened"), accepted, false));
        assert!(!hidden_in_delta(2, None, accepted, false));
        assert!(!hidden_in_delta(1, Some("accepted"), accepted, false));
        // Reopened by the reviewer in this round: shown even when collapsed.
        let changed = ItemState::ChangeRequested;
        assert!(!hidden_in_delta(2, Some("accepted"), changed, false));
    }
}
