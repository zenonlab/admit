//! Cores through the SAME door as memory (DESIGN.md section 10). Pure: the machine's core count, the jobs' core
//! counts and ranks are values.
//!
//! ⚠️ NEVER a second door for cores: two ledgers and two locks are two judges that can each hold what the other
//! waits for. ⚠️ NEVER let cores held by a LESS important job make a job wait: sharing cores slows, it never
//! freezes; the kernel's weight by rank gives the important job the cores first.

/// Cores a job may be given on this machine: its logical cores minus `reserve` (machine file `reserve-cores`,
/// default 0), never zero (a machine of one core still runs one job at a time).
/// Why 0 by default: the human's programs get the cores first through the KERNEL WEIGHT of each job's rank
/// (`linux_cpu_weight`, `windows_priority_class`), and a lone build given every core is never slower. A reserve
/// only shrinks what the jobs of the door are told to use (a desktop that wants cores kept even from weights).
pub fn usable_cores(machine: u32, reserve: u32) -> u32 {
    machine.saturating_sub(reserve).max(1)
}

/// A running job's cores as the ledger says them; `cores: None` = undeclared (an older reader's line, a long-lived
/// server): counted as NO core. ⚠️ Never as every core: an undeclared AI server of rank 2 living for hours would make
/// every build wait for its end (DESIGN.md section 10); guessing low only slows, the kernel weight orders the rest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoresHeld {
    pub name: String,
    pub cores: Option<u32>,
    pub priority: u8,
}

/// What a request for `min..=max` cores gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoreFit {
    /// Start with this many (between min and max).
    Given(u32),
    /// Jobs at least as important hold the cores: wait for one to end. `held` = what they hold, the biggest named.
    Wait { usable: u32, held: u32, biggest: Option<(String, u32)> },
    /// The minimum is above every usable core of the machine: waiting cannot help.
    Impossible { usable: u32, min: u32 },
}

/// The decision, under the machine lock with the same ledger reading as the memory addition. `machine` None =
/// the OS did not say (then the job gets its minimum: never refused for a number nobody could read).
pub fn cores_fit(machine: Option<u32>, reserve: u32, held: &[CoresHeld], priority: u8, min: u32, max: u32) -> CoreFit {
    let min = min.max(1);
    let max = max.max(min);
    let Some(machine) = machine else { return CoreFit::Given(min) };
    let usable = usable_cores(machine, reserve);
    if min > usable {
        return CoreFit::Impossible { usable, min };
    }
    let counted: Vec<(&str, u32)> =
        held.iter().filter(|h| h.priority >= priority).map(|h| (h.name.as_str(), h.cores.unwrap_or(0).min(usable))).collect();
    let taken = counted.iter().map(|(_, c)| *c).fold(0u32, u32::saturating_add);
    let free = usable.saturating_sub(taken);
    if free >= min {
        return CoreFit::Given(free.min(max));
    }
    let biggest = counted.iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0))).map(|(n, c)| ((*n).to_string(), *c));
    CoreFit::Wait { usable, held: taken, biggest }
}

/// A request made from INSIDE a door job that holds cores (`inherited` = the `ADMIT_CORES` its own process was
/// given: a test that starts builds, forge under WSL started by forge on Windows): those cores are the parent's. It
/// gets at most them, never waits and is never counted again. ⚠️ Without this, the child waits for cores its own
/// parent holds until the parent ends: forever (deadlock). `None` = not nested, decide at the door.
pub fn nested_cores(inherited: Option<u32>, max: u32) -> Option<u32> {
    inherited.filter(|p| *p >= 1).map(|p| max.max(1).min(p))
}

/// (granted, asked) when the door gave fewer cores than the job could have used here: `max`, or every usable core of
/// the machine when it asked more. `None` = a full grant, no cores declared, or a machine nobody could read.
pub fn short_grant(given: Option<u32>, max: u32, machine: Option<u32>, reserve: u32) -> Option<(u32, u32)> {
    let asked = max.min(usable_cores(machine?, reserve));
    given.filter(|g| *g < asked).map(|g| (g, asked))
}

/// The line of the wait report for a short grant: `cores <granted> <asked>`; `None` = a full grant, nothing to say.
/// ⚠️ FROZEN format, read by assay (`short_of_cores`); a reader that knows only `wait` and `done` ignores it.
pub fn cores_line(granted: u32, asked: u32) -> Option<String> {
    (granted < asked).then(|| format!("cores {granted} {asked}\n"))
}

/// `"4"` or `"2-8"` (the CLI's `--cores`): (min, max). Zero, a reversed range or text = None.
pub fn parse_cores(text: &str) -> Option<(u32, u32)> {
    let (a, b) = text.split_once('-').unwrap_or((text, text));
    let (min, max): (u32, u32) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    (min >= 1 && max >= min).then_some((min, max))
}

/// ⚠️ NO hard cap of the cores (CPU quota, CPU rate): a capped job is slower even when the machine is idle
/// (forge measured it on builds, 2026-12-06). The count stops two jobs from being told the same cores; the weight
/// gives the more important work the processor first.
///
/// The Windows priority class of a job of this rank (the job object's JOB_OBJECT_LIMIT_PRIORITY_CLASS, applied to
/// every process in it): background 0 ⇒ IDLE, builds 1 ⇒ BELOW_NORMAL, the human's work 2 and above ⇒ NORMAL.
pub fn windows_priority_class(priority: u8) -> u32 {
    const IDLE: u32 = 0x40;
    const BELOW_NORMAL: u32 = 0x4000;
    const NORMAL: u32 = 0x20;
    match priority {
        0 => IDLE,
        1 => BELOW_NORMAL,
        _ => NORMAL,
    }
}

/// The kernel weight of a rank: Linux `CPUWeight` (1..=10000, default 100). Background 0 ⇒ 20, builds 1 ⇒ 50,
/// what the human waits for 2 ⇒ 100 (the desktop's own weight), higher ranks above it.
pub fn linux_cpu_weight(priority: u8) -> u32 {
    match priority {
        0 => 20,
        1 => 50,
        p => 100u32.saturating_mul(u32::from(p) - 1).min(10_000),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(name: &str, cores: Option<u32>, priority: u8) -> CoresHeld {
        CoresHeld { name: name.into(), cores, priority }
    }

    #[test]
    fn the_reserve_comes_off_the_machine_and_one_core_always_stays() {
        assert_eq!(usable_cores(32, 0), 32);
        assert_eq!(usable_cores(16, 4), 12);
        assert_eq!(usable_cores(4, 9), 1);
        assert_eq!(usable_cores(1, 0), 1);
    }

    /// Sabotages: a full grant said short, a machine smaller than the wish said short, the reserve forgotten.
    #[test]
    fn a_grant_is_short_only_below_what_this_machine_could_give() {
        assert_eq!(short_grant(Some(1), 7, Some(16), 0), Some((1, 7)));
        assert_eq!(short_grant(Some(7), 7, Some(16), 0), None, "all it asked");
        assert_eq!(short_grant(Some(16), 64, Some(16), 0), None, "all the machine has");
        assert_eq!(short_grant(Some(12), 64, Some(16), 4), None, "all the reserve leaves");
        assert_eq!(short_grant(Some(11), 64, Some(16), 4), Some((11, 12)));
        assert_eq!((short_grant(None, 7, Some(16), 0), short_grant(Some(1), 7, None, 0)), (None, None));
        assert_eq!(cores_line(1, 7).as_deref(), Some("cores 1 7\n"));
        assert_eq!(cores_line(7, 7), None);
        assert_eq!(crate::waited_ms("wait a 5\ncores 1 7\ndone a 9\n", 99), 4, "a reader of waits is not disturbed");
    }

    #[test]
    fn a_job_gets_what_fits_between_its_min_and_max() {
        let r = 0;
        assert_eq!(cores_fit(Some(16), r, &[], 1, 1, 64), CoreFit::Given(16));
        assert_eq!(cores_fit(Some(16), r, &[h("build", Some(10), 1)], 1, 2, 64), CoreFit::Given(6));
        assert_eq!(cores_fit(Some(16), r, &[h("build", Some(10), 1)], 1, 2, 4), CoreFit::Given(4));
        assert_eq!(cores_fit(Some(16), r, &[h("build", Some(10), 1)], 1, 6, 8), CoreFit::Given(6), "exactly the minimum left");
    }

    #[test]
    fn a_job_waits_only_for_jobs_at_least_as_important() {
        let r = 0;
        let busy = [h("bench vm", Some(4), 0), h("build", Some(12), 1)];
        assert_eq!(cores_fit(Some(16), r, &busy, 2, 4, 8), CoreFit::Given(8), "the human's job never waits for builds");
        assert_eq!(
            cores_fit(Some(16), r, &busy, 1, 6, 8),
            CoreFit::Wait { usable: 16, held: 12, biggest: Some(("build".into(), 12)) },
            "a build waits for a build, not for the background VM"
        );
        assert_eq!(cores_fit(Some(16), r, &busy, 0, 1, 8), CoreFit::Wait { usable: 16, held: 16, biggest: Some(("build".into(), 12)) });
    }

    #[test]
    fn an_undeclared_job_counts_as_no_core() {
        let r = 0;
        let ai = [h("ai server", None, 2)];
        assert_eq!(cores_fit(Some(16), r, &ai, 1, 1, 16), CoreFit::Given(16), "a long-lived undeclared server never stops a build");
        assert_eq!(cores_fit(Some(16), r, &[h("build", Some(10), 1), h("old forge", None, 1)], 1, 1, 16), CoreFit::Given(6));
    }

    #[test]
    fn only_the_impossible_is_refused_and_an_unread_machine_gives_the_minimum() {
        assert_eq!(cores_fit(Some(8), 1, &[], 1, 8, 8), CoreFit::Impossible { usable: 7, min: 8 });
        assert_eq!(cores_fit(None, 0, &[h("x", None, 9)], 0, 3, 8), CoreFit::Given(3));
        assert_eq!(cores_fit(Some(8), 0, &[], 1, 0, 0), CoreFit::Given(1), "a zero range is one core at least");
    }

    #[test]
    fn a_nested_request_gets_its_parents_cores_and_never_waits() {
        assert_eq!(nested_cores(Some(6), 12), Some(6), "never more than the parent holds");
        assert_eq!(nested_cores(Some(6), 2), Some(2));
        assert_eq!(nested_cores(Some(6), 0), Some(1));
        assert_eq!(nested_cores(None, 8), None, "not nested: the door decides");
        assert_eq!(nested_cores(Some(0), 8), None, "a zero inherited is no parent");
    }

    #[test]
    fn the_wait_names_the_biggest_holder_and_ties_go_by_name() {
        let r = 0;
        let busy = [h("b", Some(4), 1), h("a", Some(4), 1)];
        assert_eq!(cores_fit(Some(8), r, &busy, 1, 1, 1), CoreFit::Wait { usable: 8, held: 8, biggest: Some(("a".into(), 4)) });
    }

    #[test]
    fn core_ranges_parse_strictly() {
        assert_eq!(parse_cores("4"), Some((4, 4)));
        assert_eq!(parse_cores("2-8"), Some((2, 8)));
        assert_eq!(parse_cores("0"), None);
        assert_eq!(parse_cores("8-2"), None);
        assert_eq!(parse_cores("x"), None);
    }

    #[test]
    fn kernel_weights_follow_the_rank() {
        assert_eq!((windows_priority_class(0), windows_priority_class(1), windows_priority_class(2), windows_priority_class(9)), (0x40, 0x4000, 0x20, 0x20));
        assert_eq!((linux_cpu_weight(0), linux_cpu_weight(1), linux_cpu_weight(2), linux_cpu_weight(3)), (20, 50, 100, 200));
        assert_eq!(linux_cpu_weight(255), 10_000);
    }
}
