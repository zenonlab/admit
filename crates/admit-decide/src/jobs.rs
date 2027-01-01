//! What admit says about one job: whether `admit jobs` lists it, and the code its end gives the caller.

/// Whether `admit jobs` lists a registered entry. 🛑 A LEASE is never listed: it is memory declared, no work
/// running. 2026-12-20: the agent's end-of-turn reminder told it to stop the idle build dirs' lease as « heavy
/// work », and the OS updates (`admit jobs` = postpone) would wait forever behind a lease that never ends.
pub fn listed_as_work(priority: u8, below: u8, lease: bool) -> bool {
    priority < below && !lease
}

/// The processor time a ledger entry is judged idle on (ms). A LEASE never works: always 0, so its window ends whoever
/// holds it. 🛑 NEVER its keeper's time: another account's job object cannot be read, and unreadable = never idle.
/// 2026-12-23: a service of the machine held a lease of 6 GB, no ordinary program could ever ask for it.
pub fn time_worked(read: Option<u64>, lease: bool) -> Option<u64> {
    if lease { Some(0) } else { read }
}

/// Whether stopping a ledger entry loses nothing, so that a waiting request may ask it: measured idle over its window,
/// or a LEASE while no job works (`working`). A lease is memory put down, no work: watching it teaches nothing, and
/// with no job left to end nothing else can make the room. While a job works the lease keeps its window: that job may
/// end first, and a warm build directory is kept. 2026-12-23: every request waited 60 s before 6 GB nobody used.
pub fn nothing_lost(step: Option<crate::IdleStep>, lease: bool, working: bool) -> bool {
    step.is_some_and(|s| s.idle) || (lease && !working)
}

/// The code a job's end gives the caller, and what to say when a signal ended it (`name`, never silent). A shell's own
/// rule: 128 + the signal. 🛑 NEVER 1 for a signal: 2026-12-22, QEMU died of a segmentation fault on a GitHub runner,
/// admit answered 1 without a word, and the journal held nothing to read. No code and no signal = 1.
pub fn ended(name: &str, code: Option<i32>, signal: Option<i32>) -> (i32, Option<String>) {
    match (code, signal) {
        (Some(c), _) => (c, None),
        (None, Some(s)) => (128 + s, Some(format!("admit: {name}: killed by signal {s} (exit {})", 128 + s))),
        (None, None) => (1, None),
    }
}

/// What an admit program carries in its own file, followed by its build's number and `;`: read from the FILE a process
/// runs, so any admit, however old, can be told apart without asking it and without a list of places.
pub const BUILD_MARK: &str = "admit-build-mark:";

/// The build number written in a program's bytes. `None` = no mark: a build from before marks, so older than any marked
/// one. The mark alone (this very constant, in a program that reads marks) is no number and is passed over.
pub fn build_of(program: &[u8]) -> Option<u64> {
    let mark = BUILD_MARK.as_bytes();
    let after = program.windows(mark.len()).enumerate().filter(|(_, w)| *w == mark).map(|(at, _)| &program[at + mark.len()..]);
    after.filter_map(|rest| std::str::from_utf8(&rest[..rest.iter().take(21).position(|b| *b == b';')?]).ok()?.parse().ok()).next()
}

/// Whether a program built as `theirs` is older than `mine`.
pub fn older_build(theirs: Option<u64>, mine: u64) -> bool {
    theirs.is_none_or(|t| t < mine)
}

/// The service this process runs in, read from its `/proc/self/cgroup`, when the SAME manager makes the job's
/// scope (`root`: the system manager, otherwise the user's own): the scope is bound to it, so stopping the service
/// stops the job. `None` = not in a service of that manager (a terminal, a desktop session, a container without
/// systemd): nothing to follow.
///
/// 🛑 A scope lives OUTSIDE the cgroup of whoever asked for it: without this link, `systemctl stop` of the service
/// killed `admit run` alone and its job went on, holding its memory and its cores with nobody left to stop it
/// (2026-12-22: a VM stopped that way kept its place, the next one waited 600 s at the door and gave up).
pub fn service_of(cgroup: &str, root: bool) -> Option<&str> {
    let path = cgroup.lines().find_map(|l| l.strip_prefix("0::"))?;
    let (above, unit) = path.rsplit_once('/')?;
    // `user@<uid>.service` holds a user's manager: what is under it is that manager's, itself is the system's.
    let users = above.split('/').any(|p| p.starts_with("user@"));
    (unit.ends_with(".service") && !unit.starts_with("user@") && users != root).then_some(unit)
}

/// A unit's name written as the value of a `--property=` naming units (`BindsTo`, `After`): systemd reads such a value
/// as WORDS and takes one level of `\` away. A desktop's autostart service is named `app-first\x2dstart@autostart.service`:
/// written as it is, « Unit app-firstx2dstart@autostart.service not found », and no job started from it (2026-12-27).
pub fn unit_in_property(name: &str) -> String {
    name.replace('\\', "\\\\")
}

/// The links that make a job's scope end with `service`, given the first line of `systemd-run --version`.
///
/// 🛑 `BindsTo` alone follows a stop and a crash, NEVER a restart: systemd hands a restart on as a restart, which a
/// scope cannot do, and drops it (2027-01-01, measured on systemd 263: a service restarted, its job lived on with 31 GB
/// of card memory and nobody left to stop it). `StopPropagatedFrom` is what turns a restart into a stop; before systemd
/// 249 it does not exist and naming it would have the scope refused.
pub fn links_to(service: &str, version: &str) -> Vec<String> {
    let number = version.split_whitespace().nth(1).and_then(|n| n.split(|c: char| !c.is_ascii_digit()).next()?.parse::<u32>().ok());
    let unit = unit_in_property(service);
    let known = if number.is_some_and(|n| n >= 249) { &["BindsTo", "After", "StopPropagatedFrom"][..] } else { &["BindsTo", "After"] };
    known.iter().map(|link| format!("--property={link}={unit}")).collect()
}

/// What a signal is sent to: `pid` alone, or the group it leads (`group`, a negative number, kill(2)). `None` = refused.
/// 🛑 0 is the caller's OWN group and -1 EVERY process of the machine: neither is ever a target, nor process 1, nor a
/// number too big for a pid, which would turn negative (2026-12-23: a whole server ended by `kill(-1)`).
pub fn signal_target(pid: u32, group: bool) -> Option<i32> {
    let pid = i32::try_from(pid).ok().filter(|p| *p > 1)?;
    Some(if group { -pid } else { pid })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signal_never_targets_everyone_nor_the_caller_itself() {
        for pid in [0, 1, u32::MAX, 1 << 31, (1 << 31) + 1] {
            assert_eq!((signal_target(pid, true), signal_target(pid, false)), (None, None), "{pid}");
        }
        assert_eq!(signal_target(1_398_999, true), Some(-1_398_999), "the whole number, never its first digit");
        assert_eq!(signal_target(1_398_999, false), Some(1_398_999));
        assert_eq!(signal_target(2, true), Some(-2));
    }

    #[test]
    fn a_build_is_read_from_the_programs_own_bytes() {
        let file = |tail: &str| [b"\x7fELF\xff", BUILD_MARK.as_bytes(), b"\0text ", BUILD_MARK.as_bytes(), tail.as_bytes()].concat();
        assert_eq!(build_of(&file("1798000000;\0")), Some(1798000000), "the bare constant before it is passed over");
        assert_eq!(build_of(&file("1798000000")), None, "never a number cut short");
        assert_eq!(build_of(&file("")), None);
        assert_eq!(build_of(b"an admit from before marks"), None);
    }

    #[test]
    fn only_a_build_before_mine_is_older_and_an_unmarked_one_is() {
        assert!(older_build(Some(1), 2));
        assert!(!older_build(Some(2), 2) && !older_build(Some(3), 2));
        assert!(older_build(None, 0));
    }

    #[test]
    fn a_lease_is_judged_idle_whoever_holds_it_and_at_once_when_nothing_works() {
        assert_eq!(time_worked(None, true), Some(0), "another account's lease can be judged");
        assert_eq!(time_worked(Some(900), true), Some(0), "its keeper's own time is no work");
        assert_eq!((time_worked(None, false), time_worked(Some(900), false)), (None, Some(900)), "a job is what the kernel says");
        let step = |idle| Some(crate::IdleStep { idle, first: (0, 0), look_in_ms: None });
        assert!(nothing_lost(step(false), true, false), "no job left to end: the lease is asked now");
        assert!(!nothing_lost(step(false), true, true), "a job may end first: the lease keeps its window");
        assert!(nothing_lost(step(true), true, true) && nothing_lost(step(true), false, true), "its window over");
        assert!(!nothing_lost(step(false), false, false) && !nothing_lost(None, false, false), "a job is never asked on a guess");
    }

    #[test]
    fn a_lease_is_never_listed_as_work() {
        assert!(listed_as_work(1, 2, false));
        assert!(!listed_as_work(1, 2, true), "a lease is memory declared, no work");
        assert!(!listed_as_work(2, 2, false), "below means strictly below");
        assert!(listed_as_work(254, u8::MAX, false));
    }

    #[test]
    fn a_signal_is_said_by_name_and_never_answers_one() {
        assert_eq!(ended("bench VM", Some(7), None), (7, None));
        assert_eq!(ended("bench VM", None, Some(11)), (139, Some("admit: bench VM: killed by signal 11 (exit 139)".into())));
        assert_eq!(ended("bench VM", None, None), (1, None));
    }

    #[test]
    fn a_job_follows_the_service_of_the_manager_that_makes_its_scope() {
        let system = "0::/system.slice/bench-vm.service\n";
        let user = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/ai.service\n";
        assert_eq!(service_of(system, true), Some("bench-vm.service"));
        assert_eq!(service_of(user, false), Some("ai.service"));
        // Another manager's unit is unknown to this one: named, the scope would be refused.
        assert_eq!(service_of(user, true), None);
        assert_eq!(service_of(system, false), None);
        // Old hierarchies listed first are skipped, the unified line is the one systemd owns.
        assert_eq!(service_of("1:name=systemd:/x.service\n0::/system.slice/a.service\n", true), Some("a.service"));
    }

    #[test]
    fn a_unit_name_with_an_escape_keeps_it_through_systemd_s_reading() {
        assert_eq!(unit_in_property("a.service"), "a.service");
        assert_eq!(unit_in_property(r"app-first\x2dstart@autostart.service"), r"app-first\\x2dstart@autostart.service");
    }

    #[test]
    fn a_job_follows_a_restart_of_its_service_wherever_systemd_can_say_it() {
        let all = ["--property=BindsTo=a.service", "--property=After=a.service", "--property=StopPropagatedFrom=a.service"];
        for recent in ["systemd 263 (263-2-arch)", "systemd 249 (249.11-0ubuntu3)", "systemd 257~rc1"] {
            assert_eq!(links_to("a.service", recent), all, "{recent}");
        }
        for old in ["systemd 248 (248.3)", "systemd 247", "", "unreadable"] {
            assert_eq!(links_to("a.service", old), all[..2], "{old:?}");
        }
        assert_eq!(links_to(r"a\x2d.service", "")[0], r"--property=BindsTo=a\\x2d.service");
    }

    #[test]
    fn nothing_to_follow_outside_a_service() {
        for cgroup in ["0::/user.slice/user-1000.slice/session-2.scope\n", "0::/user.slice/user-1000.slice/user@1000.service\n", "0::/\n", "", "1:cpu:/a.service\n"] {
            assert_eq!((service_of(cgroup, true), service_of(cgroup, false)), (None, None), "{cgroup:?}");
        }
    }
}
