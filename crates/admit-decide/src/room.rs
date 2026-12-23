//! The applications' room (DESIGN.md section 3): what the programs of the user may hold together, whatever the
//! door promised to its jobs. Pure: every number is measured by the caller.

use crate::plan::split_caps;

/// The room of the applications, MB. The ONLY thing a box takes its cap from: its fields are private, so no caller
/// can hand the boxes a bare number nobody checked against what the programs hold.
///
/// Attack measured on a real desktop (2026-12-23): a sentinel started beside a build took the 9.3 GB promised to
/// the build off a room of about 10 GB AFTER the room had been made safe. Nothing was left, every program was
/// capped at what it held and died at its next allocation: browser, terminals and services within a second. So
/// 🛑 the guarantee is given twice: when the room is planned (`plan`) and, whatever that plan was worth, at the
/// last gate before the kernel (`split`), on what is held and left THERE AND THEN. A wrong, old or badly
/// subtracted plan can then make a room too wide or too narrow, never a program that may not grow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
    mb: u64,
    raised: bool,
    floor_mb: u64,
}

/// What every program may still take together, MB: the floor, or less when the machine itself has less (half the
/// floor is kept for the system), so a runaway re-planned at each warning still stops before the machine freezes.
fn head_mb(floor_mb: u64, left_mb: Option<u64>) -> u64 {
    left_mb.map_or(floor_mb, |l| floor_mb.min(l.saturating_sub(floor_mb / 2)))
}

impl Room {
    /// `planned_mb` = the plan's share, `promised_mb` = what the door's jobs may STILL take (never their whole
    /// ceiling: what they hold is already measured, in the system's part or in the session), `using_mb` = what the
    /// session holds, `left_mb` = memory left on the machine (`None` = unreadable), `floor_mb` = the room every
    /// program keeps to grow (0 = none: a test's own small box).
    pub fn plan(planned_mb: u64, promised_mb: u64, using_mb: u64, left_mb: Option<u64>, floor_mb: u64) -> Room {
        let least = using_mb.saturating_add(head_mb(floor_mb, left_mb));
        let room = planned_mb.saturating_sub(promised_mb);
        Room { mb: room.max(least), raised: room < least, floor_mb }
    }

    pub fn mb(self) -> u64 {
        self.mb
    }

    /// The session held more than its planned share: the plan was raised, said by the caller.
    pub fn raised(self) -> bool {
        self.raised
    }

    /// (cap, warning) of each box, by what each holds NOW: the last gate. `door_mb` = what the door's jobs hold,
    /// `left_mb` = memory left now.
    ///
    /// Attack: a machine really short (under half the floor left) left no program anything, and all of them died
    /// together again. So the one holding the MOST stops first, alone; every other keeps half of what is left.
    pub fn split(self, door_mb: u64, uses: &[u64], left_mb: Option<u64>) -> Vec<(u64, u64)> {
        let held = uses.iter().fold(0u64, |a, &u| a.saturating_add(u));
        let mut caps = split_caps(self.mb.saturating_sub(door_mb).max(held.saturating_add(head_mb(self.floor_mb, left_mb))), uses);
        let spare = self.floor_mb.min(left_mb.map_or(self.floor_mb, |l| l / 2));
        let biggest = (0..uses.len()).max_by_key(|&i| uses[i]);
        for (i, (cap, &used)) in caps.iter_mut().zip(uses).enumerate() {
            if Some(i) != biggest {
                *cap = (*cap).max((used.saturating_add(spare), used.saturating_add(spare / 2)));
            }
        }
        caps
    }
}

#[cfg(test)]
mod room_tests {
    use super::Room;

    fn plan(planned: u64, promised: u64, using: u64, left: Option<u64>, floor: u64) -> (u64, bool) {
        let r = Room::plan(planned, promised, using, left, floor);
        (r.mb(), r.raised())
    }

    #[test]
    fn a_session_is_never_capped_at_what_it_already_holds() {
        assert_eq!(plan(14000, 0, 8000, None, 1024), (14000, false));
        assert_eq!(plan(9024, 0, 8000, None, 1024), (9024, false), "exactly enough is not raised");
        assert_eq!(plan(14000, 0, 13500, None, 1024), (14524, true), "every program would fail at once");
        assert_eq!(plan(0, 0, u64::MAX, None, 1), (u64::MAX, true), "never wraps");
        assert_eq!(plan(14000, 5000, 1000, Some(9000), 1024), (9000, false), "a promise that fits is kept out");
    }

    /// The numbers of 2026-12-23: a room of 10370, a build and its zone promised 9312, 7137 MB left.
    #[test]
    fn a_big_build_never_takes_the_room_the_programs_need_to_live() {
        let uses = [3000, 900, 100];
        let room = Room::plan(10_370, 9_312, uses.iter().sum(), Some(7_137), 3_072);
        assert_eq!((room.mb(), room.raised()), (7_072, true));
        for ((cap, _), used) in room.split(0, &uses, Some(7_137)).into_iter().zip(uses) {
            assert_eq!(cap, used + 3_072, "every program may still grow");
        }
    }

    /// Whatever the plan was worth (wrong, old, eaten by the door's jobs), the last gate leaves every program room
    /// to grow while the machine has memory; short of it, one program stops, the biggest, never all of them.
    #[test]
    fn no_plan_however_wrong_can_stop_a_program_from_growing() {
        let steps = [0u64, 1, 700, 1536, 1537, 3072, 9000, 20_000];
        for planned in steps {
            for door in steps {
                for left in steps {
                    for uses in [vec![0], vec![4000], vec![3000, 900, 100], vec![9000, 9000]] {
                        let held: u64 = uses.iter().sum();
                        let caps = Room::plan(planned, 0, 0, None, 3072).split(door, &uses, Some(left));
                        assert_eq!(caps.len(), uses.len());
                        let given = planned.max(3072).saturating_sub(door).saturating_sub(held);
                        let stopped: Vec<u64> = caps.iter().zip(&uses).filter(|&(&(cap, _), &used)| cap == used).map(|(_, &used)| used).collect();
                        if left > 1 {
                            assert_eq!(stopped.len(), usize::from(left <= 1536 && given == 0), "{planned} {door} {left} {uses:?}: {caps:?}");
                            assert!(stopped.iter().all(|u| uses.iter().all(|v| v <= u)), "the biggest stops, no other: {uses:?} {caps:?}");
                        }
                        for (&(cap, warn), &used) in caps.iter().zip(&uses) {
                            let free = cap - used;
                            assert!(left < 4608 || free >= 3072, "{planned} {door} {left} {uses:?}: less than the floor");
                            assert!(free <= given.max(left.saturating_sub(1536)).max((left / 2).min(3072)), "{planned} {door} {left} {uses:?}: more than the plan and the machine");
                            assert!(warn >= used && warn <= cap);
                        }
                    }
                }
            }
        }
    }

    /// Brute force: while the machine has memory left, every program may grow; the room given past what is held
    /// never eats the half floor kept for the system, unless the plan itself holds it.
    #[test]
    fn the_guarantee_follows_the_memory_really_left() {
        let steps = [0u64, 1, 700, 1536, 1537, 3072, 9000, 20_000];
        for planned in steps {
            for promised in steps {
                for using in steps {
                    for left in steps {
                        let (room, raised) = plan(planned, promised, using, Some(left), 3072);
                        assert!(room >= using, "never under what is held");
                        assert!(left <= 1536 || room > using, "{planned} {promised} {using} {left}: no program may grow");
                        assert!(!raised || room - using <= left.saturating_sub(1536), "{planned} {promised} {using} {left}: more than the machine has");
                    }
                }
            }
        }
    }
}
