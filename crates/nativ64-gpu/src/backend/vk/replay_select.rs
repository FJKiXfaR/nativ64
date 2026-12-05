//! Work selection for an offline replay. State commands always run; no dependency graph
//! is inferred, so callers must include prerequisite passes in the selection.

use super::draw::ListState;
use super::passmap::{is_draw, is_work};
use crate::d3d12::command::Command;
use std::ops::RangeInclusive;

/// Explicit pass numbers or inclusive ranges, using the pass map's numbering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayPasses(Vec<RangeInclusive<u32>>);

impl ReplayPasses {
    pub fn parse(text: &str) -> Result<Self, String> {
        let bad =
            || format!("--passes takes all or comma-separated pass numbers/ranges, not {text:?}");
        let mut ranges = Vec::new();
        for part in text.split(',') {
            let (start, end) = part.split_once('-').unwrap_or((part, part));
            let number = |s: &str| {
                if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
                    return Err(bad());
                }
                s.parse::<u32>().map_err(|_| bad())
            };
            let (start, end) = (number(start)?, number(end)?);
            if start > end {
                return Err(bad());
            }
            ranges.push(start..=end);
        }
        Ok(Self(ranges))
    }

    pub(super) fn contains(&self, pass: u32) -> bool {
        self.0.iter().any(|r| r.contains(&pass))
    }
}

pub(super) struct ReplaySelection {
    passes: ReplayPasses,
    next: u32,
    group: Option<(Vec<u64>, u32)>,
}

impl ReplaySelection {
    pub(super) fn new(passes: ReplayPasses) -> Self {
        Self {
            passes,
            next: 0,
            group: None,
        }
    }

    /// Like the pass map, adjacent draws share a pass when their attachment resources
    /// match. A non-draw work command or a list boundary ends that group; state does not.
    pub(super) fn includes(&mut self, c: &Command, state: &ListState) -> bool {
        if !is_work(c) {
            return true;
        }
        let number = if is_draw(c) {
            let key = state.target_key();
            if self.group.as_ref().is_none_or(|(k, _)| *k != key) {
                self.group = Some((key, self.next));
                self.next += 1;
            }
            self.group.as_ref().unwrap().1
        } else {
            self.end_list();
            let n = self.next;
            self.next += 1;
            n
        };
        self.passes.contains(number)
    }

    pub(super) fn end_list(&mut self) {
        self.group = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_parses_numbers_and_inclusive_ranges() {
        let s = ReplayPasses::parse("0,5951-6170,6714,6170").unwrap();
        for n in [0, 5951, 6000, 6170, 6714] {
            assert!(s.contains(n), "{n}");
        }
        for n in [1, 5950, 6171, 6713, 6715] {
            assert!(!s.contains(n), "{n}");
        }
        for bad in ["", ",", "1,", "-1", "3-2", "1--2", "all", "4294967296"] {
            assert!(ReplayPasses::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn selection_follows_draw_groups_state_and_list_boundaries() {
        let mut s = ReplaySelection::new(ReplayPasses::parse("1,3-4").unwrap());
        let state = ListState::default();
        let draw = Command::Draw {
            vertices: 3,
            instances: 1,
            first_vertex: 0,
            first_instance: 0,
        };
        let dispatch = Command::Dispatch {
            x: 1,
            y: 1,
            z: 1,
            flags: 0,
        };
        assert!(!s.includes(&draw, &state)); // pass 0
        assert!(s.includes(&Command::SetPipeline { pipeline: 123 }, &state));
        assert!(!s.includes(&draw, &state)); // still pass 0 despite the state command
        assert!(s.includes(&dispatch, &state)); // pass 1
        assert!(!s.includes(&draw, &state)); // pass 2
        s.end_list();
        assert!(s.includes(&draw, &state)); // pass 3, new list
        assert!(s.includes(&dispatch, &state)); // pass 4
        assert!(!s.includes(&dispatch, &state)); // pass 5
    }
}
