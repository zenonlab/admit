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

/// A family of programs as the kernel reports it: every process of its box, the door's jobs started there included.
pub struct FamilyUse {
    pub pids: Vec<u32>,
    pub held_mb: u64,
}

/// A live job of the door: its processes, what they hold, the ceiling the kernel holds it under (0 = none).
pub struct JobIn {
    pub pids: Vec<u32>,
    pub held_mb: u64,
    pub ceiling_mb: u64,
}

/// Is every process of `a` in `b`? (`b` sorted; nobody = in nothing.)
fn within(a: &[u32], b: &[u32]) -> bool {
    !a.is_empty() && a.iter().all(|p| b.binary_search(p).is_ok())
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

    /// `split` with the door's jobs told apart. Windows nests a job started from a boxed program in that program's
    /// box: its memory counts there. So it brings its own ceiling, and the programs share the room as if it lived
    /// elsewhere. Attack of 2026-12-23: a 4 GB virtual machine admitted by the door filled its asker's box, and the
    /// asker was refused memory with 12.9 GB free. The warning follows what the job holds NOW: fired again as it grows.
    pub fn split_with(self, jobs: &[JobIn], families: &[FamilyUse], left_mb: Option<u64>) -> Vec<(u64, u64)> {
        let sorted = |p: &[u32]| {
            let mut v = p.to_vec();
            v.sort_unstable();
            v
        };
        let sets: Vec<Vec<u32>> = jobs.iter().map(|j| sorted(&j.pids)).collect();
        // A job inside another (a build started by a job) is already under the outer ceiling: counted once.
        let outer: Vec<usize> = (0..jobs.len()).filter(|&i| !sets[i].is_empty() && !(0..jobs.len()).any(|o| o != i && within(&sets[i], &sets[o]) && (sets[o].len() > sets[i].len() || o < i))).collect();
        let brought: Vec<(u64, u64)> = families
            .iter()
            .map(|f| {
                let all = sorted(&f.pids);
                outer.iter().filter(|&&i| within(&sets[i], &all)).fold((0u64, 0u64), |(h, c), &i| (h.saturating_add(jobs[i].held_mb), c.saturating_add(jobs[i].ceiling_mb.max(jobs[i].held_mb))))
            })
            .collect();
        let uses: Vec<u64> = families.iter().zip(&brought).map(|(f, b)| f.held_mb.saturating_sub(b.0)).collect();
        let door = outer.iter().fold(0u64, |a, &i| a.saturating_add(jobs[i].held_mb));
        let mut caps = self.split(door, &uses, left_mb);
        for ((cap, warn), (held, ceiling)) in caps.iter_mut().zip(brought) {
            *cap = cap.saturating_add(ceiling);
            *warn = warn.saturating_add(held);
        }
        caps
    }
}

/// A box past the level its warning was set at, MB (`None` = no warning set): the kernel was to say it, whether or not
/// anybody heard.
pub fn past_warning(held_mb: u64, warn_mb: Option<u64>) -> bool {
    warn_mb.is_some_and(|w| held_mb > w)
}

#[cfg(test)]
mod room_tests {
    use super::{FamilyUse, JobIn, Room, past_warning};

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

    /// The numbers of 2026-12-23: a session of 1130 MB, a virtual machine admitted for 4796 MB from it.
    #[test]
    fn a_door_job_brings_its_ceiling_into_the_box_it_was_started_from() {
        let family = |pids: &[u32], held_mb| FamilyUse { pids: pids.to_vec(), held_mb };
        let job = |pids: &[u32], held_mb, ceiling_mb| JobIn { pids: pids.to_vec(), held_mb, ceiling_mb };
        let room = Room::plan(8_000, 0, 0, None, 3_072);
        let alone = room.split(0, &[1_130, 400], Some(12_967));
        for (held, seen) in [(0, "just started"), (4_300, "grown")] {
            let caps = room.split_with(&[job(&[30, 31], held, 4_796)], &[family(&[31, 10, 30, 11], 1_130 + held), family(&[20], 400)], Some(12_967));
            let less = held.min(alone[0].0 - 1_130 - 3_072);
            assert_eq!(caps[0], (alone[0].0 - less + 4_796, 1_130 + (alone[0].0 - less - 1_130) / 2 + held), "{seen}: the programs keep their own room beside the job");
            assert_eq!(caps[1].0, alone[1].0 - less, "{seen}: the box beside gets nothing of it");
        }
        let one = |jobs: &[JobIn], fam: FamilyUse| room.split_with(jobs, &[fam], None)[0].0;
        assert_eq!(one(&[job(&[30], 100, 500), job(&[30, 31], 200, 1_000)], family(&[10, 30, 31], 300)), 7_800 + 1_000, "a job inside a job is already under the outer ceiling");
        assert_eq!(one(&[job(&[30], 0, 500), job(&[30], 0, 500)], family(&[10, 30], 0)), 8_500, "the same processes twice count once");
        assert_eq!(one(&[job(&[], 0, 500)], family(&[10], 0)), 8_000, "a job already over brings nothing");
        assert_eq!(one(&[job(&[30], 0, 500)], family(&[10], 0)), 8_000, "a job of another box brings nothing here");
        assert_eq!(one(&[job(&[30], 700, 0)], family(&[30], 700)), 7_300 + 700, "no ceiling: at least what it holds");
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

    #[test]
    fn a_box_is_short_past_its_warning_never_at_it_nor_without_one() {
        assert!(past_warning(101, Some(100)));
        assert!(!past_warning(100, Some(100)));
        assert!(!past_warning(9000, None));
    }
}
