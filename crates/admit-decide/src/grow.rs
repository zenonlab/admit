//! A RUNNING job given more memory (DESIGN.md section 12): a job near its ceiling takes the room nobody holds instead
//! of being stopped there and started again. The same addition as at the start: what every other job may still take,
//! what the waiting requests that matter as much were promised, and the floor, all come first.

use std::time::Instant;

use crate::Held;

/// The ceiling an entry counts for: what its line says, or its `<entry>.grown` mark when that is more. ⚠️ A mark whose
/// line end is missing is a write cut short: ignored, never read as a smaller number.
pub fn grown(given_mb: u64, mark: Option<&str>) -> u64 {
    mark.and_then(|t| t.strip_suffix('\n')).and_then(|t| t.parse::<u64>().ok()).map_or(given_mb, |m| m.max(given_mb))
}

/// Near its ceiling: three quarters of it. Below, a job is given nothing: room taken for nothing is room refused to the next.
pub fn near(used_mb: u64, max_mb: u64) -> bool {
    used_mb.saturating_mul(4) >= max_mb.saturating_mul(3)
}

/// The waiting requests of a priority of at least `least`, each held whole. A START counts those strictly above it
/// (`claims_above`); a job that GROWS counts its equals too: it already runs, they do not.
pub fn claims_from(least: u16, claims: &[(u64, u8, String)]) -> Vec<Held> {
    claims.iter().filter(|(_, p, _)| u16::from(*p) >= least).map(|(w, p, n)| Held { name: format!("{n} (waiting, priority {p})"), max_mb: *w, used_mb: Some(0) }).collect()
}

/// The room nobody holds: memory left, minus what everyone in `held` (the growing job included) may still take, minus
/// the floor. Unreadable = none.
pub fn room(left_mb: Option<u64>, held: &[Held], floor_mb: u64) -> u64 {
    let held_mb: u64 = held.iter().map(Held::may_grow_mb).fold(0, u64::saturating_add);
    left_mb.map_or(0, |l| l.saturating_sub(held_mb).saturating_sub(floor_mb))
}

/// The new ceiling of a job that holds `used_mb` under `max_mb` with `room_mb` nobody holds: half as much again at
/// most, never past `most_mb`. `None`: not near its ceiling, or less than an eighth to gain (a step that small would
/// only take the machine lock again and again).
pub fn step(used_mb: u64, max_mb: u64, room_mb: u64, most_mb: Option<u64>) -> Option<u64> {
    let gain = room_mb.min(max_mb / 2).min(most_mb.map_or(u64::MAX, |m| m.saturating_sub(max_mb)));
    (near(used_mb, max_mb) && gain > 0 && gain.saturating_mul(8) >= max_mb).then(|| max_mb.saturating_add(gain))
}

/// Is the next look put off? Each look inside WSL costs a `wsl.exe` start, and a job near its ceiling that got nothing
/// would otherwise take the machine lock at every turn of its owner.
pub fn put_off(in_wsl: bool, near: bool, grew: bool) -> bool {
    in_wsl || (near && !grew)
}

/// May a job look at its memory now? Only one the kernel holds to a ceiling, and not before the time it was put off to.
pub fn may_look(ceiling: bool, not_before: Option<Instant>, now: Instant) -> bool {
    ceiling && not_before.is_none_or(|t| now >= t)
}

/// What the kernel answered to a bigger ceiling: (the job has it, it is counted as before again). `None` = nobody can
/// say whether the kernel took it: the job is not told, and the bigger ceiling stays counted (the safe direction).
pub fn raised(answer: Option<bool>) -> (bool, bool) {
    (answer == Some(true), answer == Some(false))
}

/// What a Linux job holds that nobody else can take, in MB: `memory.current` minus the pages of files on a disk (`file`
/// of `memory.stat`, less `shmem`: a RAM disk gives nothing back). The kernel already counts those pages as available
/// memory, so a job that holds them may still take as much beside them.
pub fn held_mb(current: &str, stat: &str) -> Option<u64> {
    let of = |key: &str| stat.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(' '))?.trim().parse::<u64>().ok();
    let bytes: u64 = current.trim().parse().ok()?;
    let given_back = of("file")?.saturating_sub(of("shmem")?);
    Some(bytes.saturating_sub(given_back).div_ceil(1024 * 1024))
}

/// What presses on a Linux job's ceiling: `memory.current` minus the file pages the kernel drops by itself
/// (`inactive_file` of `memory.stat`), in MB. A build that read many files is not short of memory.
pub fn pressing_mb(current: &str, stat: &str) -> Option<u64> {
    let bytes: u64 = current.trim().parse().ok()?;
    let droppable: u64 = stat.lines().find_map(|l| l.strip_prefix("inactive_file "))?.trim().parse().ok()?;
    Some(bytes.saturating_sub(droppable).div_ceil(1024 * 1024))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(max_mb: u64, used_mb: Option<u64>) -> Held {
        Held { name: "x".into(), max_mb, used_mb }
    }

    #[test]
    fn pages_of_a_file_on_a_disk_are_not_held_but_a_ram_disk_is() {
        let stat = "anon 1\nfile 3145728\nfile_mapped 7\nshmem 1048576\n";
        assert_eq!(held_mb("5242880\n", stat), Some(3), "5 MB, of which 2 the kernel gives back");
        assert_eq!(held_mb("5242880\n", "file 3145728\n"), None, "unreadable: its whole ceiling is counted");
        assert_eq!(held_mb("1\n", stat), Some(0));
    }

    #[test]
    fn a_mark_raises_an_entry_and_a_torn_one_is_ignored() {
        assert_eq!(grown(1000, None), 1000);
        assert_eq!(grown(1000, Some("1500\n")), 1500);
        assert_eq!(grown(1000, Some("150")), 1000, "a write cut short");
        assert_eq!(grown(1000, Some("900\n")), 1000, "never lowered");
        assert_eq!(grown(1000, Some("x\n")), 1000);
    }

    #[test]
    fn a_job_grows_only_near_its_ceiling_and_only_by_a_step_worth_taking() {
        assert_eq!(step(750, 1000, 10_000, None), Some(1500));
        assert_eq!(step(749, 1000, 10_000, None), None, "not near");
        assert_eq!(step(900, 1000, 300, None), Some(1300), "the room bounds it");
        assert_eq!(step(900, 1000, 125, None), Some(1125));
        assert_eq!(step(900, 1000, 124, None), None, "too small a step");
        assert_eq!(step(900, 1000, 10_000, Some(1200)), Some(1200), "the caller's own cap");
        assert_eq!(step(900, 1000, 10_000, Some(1000)), None);
        assert_eq!(step(900, 1000, 10_000, Some(800)), None);
        assert_eq!(step(0, 0, 10_000, None), None, "no ceiling, nothing to raise");
    }

    /// Brute force on the contract: whatever the others hold, what everyone may still take after the step, plus the
    /// floor, still fits in the memory left.
    #[test]
    fn a_step_never_takes_what_someone_else_was_promised() {
        let sizes = [0, 100, 400, 1000, 3000];
        let mut grew = 0;
        for max in [200u64, 1000, 2000] {
            for used in [0, max * 3 / 4, max] {
                for other_max in sizes {
                    for other_used in [None, Some(0), Some(other_max / 2)] {
                        for claim in sizes {
                            for left in [0u64, 500, 2000, 6000, 12_000] {
                                for floor in [0, 1000] {
                                    let mut all = vec![held(max, Some(used)), held(other_max, other_used)];
                                    all.extend(claims_from(1, &[(claim, 1, "w".into())]));
                                    let Some(new) = step(used, max, room(Some(left), &all, floor), None) else { continue };
                                    grew += 1;
                                    all[0].max_mb = new;
                                    let taken: u64 = all.iter().map(Held::may_grow_mb).sum();
                                    assert!(new > max && taken + floor <= left, "{max} {used} {other_max} {other_used:?} {claim} {left} {floor} -> {new}");
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(grew > 100, "the search grew nothing: it proves nothing ({grew})");
        assert_eq!(room(None, &[], 0), 0, "unreadable memory gives no room");
    }

    #[test]
    fn a_growing_job_leaves_the_room_of_the_requests_that_matter_as_much() {
        let claims = [(10, 0, "low".to_string()), (20, 1, "same".to_string()), (40, 2, "high".to_string())];
        let sum = |h: Vec<Held>| h.iter().map(|h| h.max_mb).sum::<u64>();
        assert_eq!(sum(claims_from(1, &claims)), 60);
        assert_eq!(sum(crate::claims_above(1, &claims)), 40, "a start counts those strictly above");
        assert_eq!(sum(crate::claims_above(u8::MAX, &claims)), 0);
    }

    #[test]
    fn a_job_without_a_ceiling_or_put_off_is_not_looked_at() {
        let now = Instant::now();
        let later = now + std::time::Duration::from_secs(1);
        assert!(may_look(true, None, now) && may_look(true, Some(now), now) && may_look(true, Some(now), later));
        assert!(!may_look(true, Some(later), now), "put off");
        assert!(!may_look(false, None, now), "no ceiling the kernel holds");
    }

    #[test]
    fn a_refused_raise_is_uncounted_and_an_unknown_one_stays_counted() {
        assert_eq!(raised(Some(true)), (true, false));
        assert_eq!(raised(Some(false)), (false, true));
        assert_eq!(raised(None), (false, false));
    }

    #[test]
    fn a_look_is_put_off_when_it_costs_or_when_it_gave_nothing() {
        assert!(put_off(true, false, false) && put_off(true, true, true), "inside WSL each look costs");
        assert!(put_off(false, true, false));
        assert!(!put_off(false, true, true) && !put_off(false, false, false));
    }

    #[test]
    fn file_pages_the_kernel_drops_by_itself_do_not_press_on_the_ceiling() {
        let mb = 1024 * 1024;
        assert_eq!(pressing_mb(&format!("{}\n", 900 * mb), &format!("anon 1\ninactive_file {}\nactive_file 5\n", 600 * mb)), Some(300));
        assert_eq!(pressing_mb("5", "anon 1\n"), None, "unreadable: never grown on a guess");
        assert_eq!(pressing_mb("max", "inactive_file 0\n"), None);
    }
}
