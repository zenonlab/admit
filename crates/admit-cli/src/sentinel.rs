//! `admit sentinel [--plan]`: the one process per session that holds the boxes (DESIGN.md section 4).
//! `--plan` prints what it would set and changes nothing (safe on any machine, the first thing to run).
//! 🛑 It never kills: the kernel enforces the caps, the relay asks yielding jobs to give way. It is started and
//! restarted by the OS service manager (Windows: a logon task of the user, restart on failure; Linux: a systemd
//! unit; macOS: nothing to hold, the system's own compressor and swap are the guarantee).

use admit::decide::plan::{self, Kind, Policy};
use std::process::ExitCode;

/// What the sentinel decides for this machine, from measurements only.
pub struct Plan {
    pub policy: Policy,
    pub ram_mb: u64,
    pub swap_mb: u64,
    pub reserve_mb: u64,
    pub shell_mb: u64,
    /// Raised to what the session holds + the floor when its planned share is under it.
    pub apps: admit::decide::room::Room,
}

/// The shell's share when nothing measured it yet (a first boot): 512 MB.
const SHELL_FIRST_MB: u64 = 512;

pub fn decide() -> Result<Plan, String> {
    let settings = admit::settings().map_err(|e| e.to_string())?;
    let (ram_mb, swap_mb, _) = admit::machine_memory().ok_or("no box on this system (macOS: its own compressor and swap are the guarantee)")?;
    let detected = plan::detect_profile(ram_mb, admit::has_battery(), admit::has_desktop());
    let policy = settings.policy(detected)?;
    let measured = admit::system_now_mb().ok_or("the system's part is unreadable")?;
    let reserve_mb = policy.reserve_system_mb.unwrap_or_else(|| plan::system_reserve_mb(measured, settings.floor_mb));
    let shell_mb = admit::shell_need_mb().map_or(SHELL_FIRST_MB, |p| p + p / 4);
    let planned = plan::box_caps(ram_mb, reserve_mb, shell_mb, 0, policy.cap_of(Kind::Vm), policy.cap_of(Kind::RamDisk))
        .map_err(|over| format!("the boxes are {over} MB too big for this machine: lower `cap vm|ramdisk` or `reserve-system` in {}", admit::settings_path().display()))?;
    // Linux: the door's jobs live in the same slice as the programs, their use is already under this one cap.
    let (promised, left) = if cfg!(windows) { (admit::holders(&settings).iter().map(admit::decide::Held::may_grow_mb).sum(), admit::memory_left_mb()) } else { (0, None) };
    let apps = admit::decide::room::Room::plan(planned, promised, admit::session_now_mb().unwrap_or(0), left, settings.floor_mb);
    Ok(Plan { policy, ram_mb, swap_mb, reserve_mb, shell_mb, apps })
}

pub fn describe(p: &Plan) -> String {
    format!(
        "profile {} · RAM {} MB · swap {} MB · system reserve {} MB · shell {} MB · applications box {} MB · lend {}{}",
        p.policy.profile.word(),
        p.ram_mb,
        p.swap_mb,
        p.reserve_mb,
        p.shell_mb,
        p.apps.mb(),
        if plan::lend_allowed(p.policy.lend, p.swap_mb, cfg!(target_os = "linux")) { "yes" } else { "no" },
        if p.apps.raised() { " · RAISED to what the session holds + the floor (the session is bigger than its share now)" } else { "" }
    )
}

#[derive(Debug, PartialEq)]
enum Mode {
    /// Keeps the one that holds the boxes: started again when it dies, replaced by its new file.
    Supervise,
    /// Print, change nothing.
    Plan,
    /// Hold the boxes, for the supervisor of that pid.
    Hold(u32),
}

fn mode(args: &[String]) -> Option<Mode> {
    match args {
        [] => Some(Mode::Supervise),
        [a] if a == "--plan" => Some(Mode::Plan),
        [a, pid] if a == "--held-by" => pid.parse().ok().map(Mode::Hold),
        _ => None,
    }
}

/// DECLARED time: no event tells that the desktop's shell is there (`GetShellWindow` can only be asked).
#[cfg(windows)]
const SHELL_LOOK: std::time::Duration = std::time::Duration::from_millis(500);

/// 🛑 At logon the task may start BEFORE the desktop: wait for it, never leave. On 2026-12-26 the sentinel started
/// 0.5 s before the shell, left five times in a row, and the machine had no box for four days: the Task Scheduler does
/// not start again a program that ran and returned an error. Its supervisor's end still ends this wait (`hold_while`).
#[cfg(any(windows, test))]
fn first_seen<T>(mut look: impl FnMut() -> Option<T>, mut pause: impl FnMut()) -> T {
    loop {
        if let Some(seen) = look() {
            return seen;
        }
        pause();
    }
}

pub fn main(args: &[String]) -> ExitCode {
    let held_by = match mode(args) {
        None => {
            admit::err(format_args!("usage: admit sentinel [--plan]"));
            return ExitCode::from(2);
        }
        Some(Mode::Supervise) => {
            // The words that led here (`admit sentinel`: one; `admit-sentinel`: none) start it again.
            let words: Vec<String> = std::env::args().skip(1).collect();
            return match admit::own_exe() {
                Ok(exe) => ExitCode::from(admit::supervise(&exe, &words, "--plan")),
                Err(e) => {
                    admit::err(format_args!("admit sentinel: its own file: {e}"));
                    ExitCode::from(1)
                }
            };
        }
        Some(Mode::Plan) => None,
        Some(Mode::Hold(parent)) => {
            admit::hold_while(parent);
            // Before anything is measured: the machine's profile and the boxes both read the desktop.
            #[cfg(windows)]
            first_seen(admit::shell_pid, || std::thread::sleep(SHELL_LOOK));
            Some(parent)
        }
    };
    let p = match decide() {
        Ok(p) => p,
        Err(e) => {
            admit::err(format_args!("admit sentinel: {e}"));
            return ExitCode::from(4);
        }
    };
    admit::out(format_args!("{}", describe(&p)));
    match held_by {
        None => ExitCode::SUCCESS,
        Some(parent) => hold(&p, parent),
    }
}

/// Under pressure: the fewest yielding jobs that matter less than what the human uses give back the floor.
#[cfg(not(target_os = "macos"))]
fn relieve(p: &Plan) {
    let rank = p.policy.rank_of(Kind::Interactive);
    let floor = admit::settings().map_or(admit::decide::DEFAULT_FLOOR_MB, |s| s.floor_mb);
    let stopped = admit::enforce_yield(p.policy.yield_grace_s);
    let n = admit::ask_to_yield(floor, rank, "admit sentinel: memory low");
    admit::err(format_args!("admit sentinel: memory low, {n} job(s) asked to give way, {stopped} stopped (asked more than {} s ago)", p.policy.yield_grace_s));
}

#[cfg(windows)]
fn hold(p: &Plan, supervisor: u32) -> ExitCode {
    let bx = match admit::AppsBox::open(admit::APPS_BOX, p.apps) {
        Ok(b) => std::sync::Arc::new(b),
        Err(e) => {
            admit::err(format_args!("admit sentinel: applications box: {e}"));
            return ExitCode::from(1);
        }
    };
    // Read at every split: what the door's jobs hold and may take is never the programs' room.
    bx.door_from(admit::door_jobs);
    // A box near its cap: the room is measured again before any program is refused memory.
    let again = std::sync::Arc::downgrade(&bx);
    bx.on_short(move || {
        if let Some(b) = again.upgrade() {
            replan(&b);
        }
    });
    let shell = admit::shell_pid();
    let mut keep = vec![std::process::id(), supervisor];
    keep.extend(shell);
    if let Some(s) = shell {
        if let Err(e) = bx.watch(s) {
            admit::err(format_args!("admit sentinel: cannot watch the shell's tree: {e}"));
        }
        // Now that the shell is known: a family reopened from an earlier run that holds it is uncapped at once.
        let _ = bx.rebalance();
    }
    let Some(mut root) = shell else {
        admit::err(format_args!("admit sentinel: no desktop shell in this session: nothing to box"));
        return ExitCode::from(1);
    };
    admit::err(format_args!("admit sentinel: {} process(es) boxed", bx.adopt_tree(root, &keep)));
    let born = std::sync::Arc::clone(&bx);
    std::thread::spawn(move || {
        while let Some(pid) = born.next_born(u32::MAX) {
            let _ = born.adopt(pid);
        }
        // Never a sentinel that lives on without hearing its boxes: its supervisor starts another.
        admit::err(format_args!("admit sentinel: the boxes' port is gone: starting afresh"));
        std::process::exit(1);
    });
    let (Some(low), Some(high)) = (admit::LowMemory::new(), admit::LowMemory::high()) else {
        admit::err(format_args!("admit sentinel: the kernel's memory events are unavailable"));
        return ExitCode::from(1);
    };
    loop {
        low.wait(u32::MAX);
        // The desktop restarted (a new shell): watch it, never box it, it keeps the boxes' names from now on.
        if let Some(s) = admit::shell_pid().filter(|s| *s != root) {
            if bx.watch(s).is_ok() {
                keep.push(s);
                root = s;
            }
        }
        // A process born outside the shell's tree is boxed here at the latest (DESIGN.md section 9).
        bx.adopt_tree(root, &keep);
        relieve(p);
        replan(&bx);
        // The low event stays signaled while memory is low: wait for the kernel's HIGH event before acting
        // again (no busy loop, no timer).
        high.wait(u32::MAX);
        replan(&bx);
    }
}

/// The system's part and the session's use move (a VM grows, a RAM disk empties): the cap follows them at every
/// memory event, never on a timer.
#[cfg(windows)]
fn replan(bx: &admit::AppsBox) {
    match decide() {
        Ok(p) => {
            if let Err(e) = bx.set_room(p.apps) {
                admit::err(format_args!("admit sentinel: cap {}: {e}", p.apps.mb()));
            }
            admit::out(format_args!("{}", describe(&p)));
        }
        Err(e) => admit::err(format_args!("admit sentinel: {e}")),
    }
}

#[cfg(target_os = "linux")]
fn hold(p: &Plan, _supervisor: u32) -> ExitCode {
    let user = vec![format!("MemoryMax={}M", p.apps.mb() + p.shell_mb), "ManagedOOMMemoryPressure=kill".to_string()];
    let system = vec![format!("MemoryLow={}M", p.reserve_mb)];
    if std::path::Path::new("/run/systemd/system").is_dir() {
        for (slice, props) in [("user.slice", &user), ("system.slice", &system)] {
            if let Err(e) = admit::set_slice(slice, props) {
                admit::err(format_args!("admit sentinel: {e}"));
                return ExitCode::from(1);
            }
        }
    } else {
        // Said, never silent (DESIGN.md section 8): without systemd nobody owns the users' cgroups here.
        admit::err(format_args!("admit sentinel: NOT GUARANTEED: no systemd on this machine, no box is held; pressure relief only"));
    }
    // 150 ms of stall within 1 s: the kernel's own early signal, well before the cap.
    let Some(pressure) = admit::Pressure::new(150_000, 1_000_000) else {
        admit::err(format_args!("admit sentinel: no PSI on this kernel (/proc/pressure/memory): the boxes hold, nothing is relieved early"));
        loop {
            std::thread::park();
        }
    };
    loop {
        if pressure.wait(-1) {
            relieve(p);
            if let Ok(n) = decide() {
                let _ = admit::set_slice("user.slice", &[format!("MemoryMax={}M", n.apps.mb() + n.shell_mb)]);
                admit::out(format_args!("{}", describe(&n)));
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn hold(_: &Plan, _: u32) -> ExitCode {
    ExitCode::SUCCESS
}

#[cfg(test)]
mod sentinel_tests {
    use super::{Mode, first_seen, mode};

    /// A desktop that comes late is waited for, one look at a time; one already there costs no pause.
    #[test]
    fn a_late_desktop_is_waited_for_never_given_up() {
        for late in [0u32, 1, 40] {
            let (mut looks, mut pauses) = (0u32, 0u32);
            let seen = first_seen(
                || {
                    looks += 1;
                    (looks > late).then_some(looks)
                },
                || pauses += 1,
            );
            assert_eq!((seen, pauses), (late + 1, late));
        }
    }

    /// The scheduler never restarts a program that returned an error: only a repetition brings a dead sentinel back.
    #[test]
    fn the_windows_task_repeats_without_ever_doubling_the_sentinel() {
        let task = include_str!("../../../service/admit-sentinel.xml");
        let logon = task.split("<LogonTrigger>").nth(1).and_then(|t| t.split("</LogonTrigger>").next()).expect("a logon trigger");
        assert!(logon.contains("<Interval>PT5M</Interval>"), "{logon}");
        assert!(task.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
    }

    /// `--plan` is the safe first thing to run on any machine: read as "hold" it would box the session for real.
    #[test]
    fn plan_only_prints_and_anything_else_is_refused() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(mode(&a(&[])), Some(Mode::Supervise));
        assert_eq!(mode(&a(&["--plan"])), Some(Mode::Plan));
        assert_eq!(mode(&a(&["--held-by", "42"])), Some(Mode::Hold(42)));
        for bad in [&["--plans"][..], &["--plan", "x"], &["--held-by"], &["--held-by", "x"]] {
            assert_eq!(mode(&a(bad)), None, "{bad:?}");
        }
    }
}
