//! What a running job holds: its entry, its ceiling, raised while it runs when it needs more and the room is free.
use super::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// What a job holds besides its child: its ledger entry and its kernel ceiling. Dropping it ENDS what is left of the
/// job, then removes the entry; its process gone, whatever ended it, the kernel does the same (the three systems). Kept apart from the `Child` so a caller can
/// wait for the child on one thread and watch the hold on another (`Job::into_parts`).
pub struct Hold {
    pub(crate) entry: PathBuf,
    pub(crate) ceiling: bool,
    /// Raised while the job runs (`grow`), never lowered.
    max_mb: AtomicU64,
    cores: Option<u32>,
    pid: u32,
    /// The kernel's name of its box (Windows: the job object, Linux: the systemd scope).
    key: String,
    kernel: os::Kernel,
    /// It hit a ceiling that was raised since: still true for its owner.
    hit: AtomicBool,
    /// No look at growing before this moment (`admit_decide::grow::put_off`).
    not_before: Mutex<Option<Instant>>,
}

/// Between two looks at growing that cost something or gave nothing (`admit_decide::grow::put_off`). DECLARED time: no
/// kernel says « this job will need more », nor « N MB came back ».
const GROW_AGAIN: Duration = Duration::from_secs(5);

impl Hold {
    pub(crate) fn new(entry: PathBuf, ceiling: bool, max_mb: u64, cores: Option<u32>, pid: u32, key: String, kernel: os::Kernel) -> Hold {
        Hold { entry, ceiling, max_mb: AtomicU64::new(max_mb), cores, pid, key, kernel, hit: AtomicBool::new(false), not_before: Mutex::new(None) }
    }
    /// `true` when the kernel enforces the ceiling (Windows, Linux with systemd); `false` on macOS or a Linux
    /// without systemd: the addition still held at start.
    pub fn ceiling_enforced(&self) -> bool {
        self.ceiling
    }
    /// The ceiling it has now (MB): the one asked, or the last one `grow` gave.
    pub fn max_mb(&self) -> u64 {
        self.max_mb.load(Ordering::Relaxed)
    }
    /// The cores given (what `ADMIT_CORES` said to the job); `None` when the request declared none.
    pub fn cores(&self) -> Option<u32> {
        self.cores
    }
    /// The most the job ever held at once (MB), as the kernel counts it: Windows any time (even after the
    /// exit), Linux while the job runs; `None` where unknown. A caller compares it with `max_mb` to learn the
    /// job came near its ceiling (and give it more next time).
    pub fn peak_mb(&self) -> Option<u64> {
        self.kernel.peak_mb(self.pid)
    }
    /// Did the job hit its ceiling (a commit refused, or the kernel reclaiming / killing at the limit)?
    /// Windows any time (even after the exit), Linux while the job runs, `None` where unknown. A caller that
    /// sees `Some(true)` on a failed job knows WHY it failed and gives it more the next time.
    pub fn hit_ceiling(&self) -> Option<bool> {
        if self.hit.load(Ordering::Relaxed) { Some(true) } else { self.kernel.hit(self.pid, self.max_mb()) }
    }
    /// Turns down the ask read by `asked_to_yield` (a lease whose release failed: its memory is still held, so it
    /// stays registered). The asker never asks the same job twice; another request may.
    pub fn decline_ask(&self) {
        let _ = fs::remove_file(yield_mark(&self.entry));
    }

    /// `Some(who)`: a more important job waits for the room this one holds (only for a job started with
    /// `yields`). The caller stops the job, drops this hold, then starts it again with `wait`: the door lets it
    /// back once the more important job no longer needs the room. A request whose asker died is void.
    pub fn asked_to_yield(&self) -> Option<String> {
        let text = fs::read_to_string(yield_mark(&self.entry)).ok()?;
        let (asker, who) = text.trim_end().split_once(' ')?;
        let (pid, start) = admit_decide::parse_ledger_name(asker)?;
        // The asker waits with a claim it holds the life lock of: that lock decides first, never a guessed pid.
        admit_decide::entry_alive(asker_holds_claim(self.entry.parent()?, asker), || os::alive(pid, start)).then(|| who.to_string())
    }

    /// Gives the RUNNING job more memory when it nears its ceiling and nobody else holds the room: the new ceiling, or
    /// `None` when nothing changed. For the owner of a job whose size was MEASURED, never declared (a build, `admit run
    /// --learn`), at each turn of its watch: cheap far from the ceiling (one kernel read, no lock). `most` = the owner's
    /// own cap. 🛑 NEVER for a job sized by its declaration (a VM): full by design, it would take the room for nothing.
    /// What the job was told (`ADMIT_CEILING_MB`) does not change: too low, the safe direction.
    pub fn grow(&self, most: Option<u64>) -> Option<u64> {
        let mut not_before = self.not_before.lock().unwrap_or_else(|e| e.into_inner());
        if !admit_decide::grow::may_look(self.ceiling, *not_before, Instant::now()) {
            return None;
        }
        let mark = fs::read_to_string(wsl_mark(&self.entry)).ok();
        let unit = mark.as_deref().and_then(admit_decide::parse_wsl_unit);
        let used = match unit {
            Some((d, u)) => admit_decide::guest::unit_under_limit(u, &os::wsl_head(d, &[admit_decide::wsl_unit_cgroup_file(u), admit_decide::guest::wsl_unit_max_file(u)])).map(|(used, _)| used),
            None => os::job_pressing_mb(self.pid, &self.key),
        };
        let near = used.filter(|u| admit_decide::grow::near(*u, self.max_mb()));
        let grew = near.and_then(|u| self.grow_under_lock(u, unit, most));
        if admit_decide::grow::put_off(unit.is_some(), near.is_some(), grew.is_some()) {
            *not_before = Some(Instant::now() + GROW_AGAIN);
        }
        grew
    }

    /// The decision, under the machine lock with the reading a start makes. 🛑 ORDER: the ledger FIRST, the kernel after:
    /// between the two the door counts more than the job may take, never less.
    fn grow_under_lock(&self, used_mb: u64, unit: Option<(&str, &str)>, most: Option<u64>) -> Option<u64> {
        let dir = self.entry.parent()?;
        let _lock = os::MachineLock::take(dir).ok()?;
        let settings = settings().ok()?;
        let mine = lineage();
        let entries: Vec<_> = live_entries(dir).into_iter().filter(|(_, pid, _)| !mine.contains(pid)).collect();
        let me = &entries.iter().find(|(path, _, _)| *path == self.entry)?.2;
        let mut held = held_from(&entries, &settings).0;
        held.extend(admit_decide::grow::claims_from(u16::from(me.rank.priority), &live_claims(dir, None)));
        let max = self.max_mb();
        let new = admit_decide::grow::step(used_mb, max, admit_decide::grow::room(memory_left_mb(), &held, settings.floor_mb), most)?;
        let mark = grown_mark(&self.entry);
        let before = fs::read(&mark).ok();
        fs::write(&mark, format!("{}\n", new.max(me.max_mb))).ok()?;
        // Hit under the ceiling that goes away: the kernel's own answer is lost with it (Windows compares a peak).
        self.hit.fetch_or(self.hit_ceiling() == Some(true), Ordering::Relaxed);
        let (given, counted_as_before) = admit_decide::grow::raised(self.kernel.raise(self.pid, &self.key, unit, max, new));
        if counted_as_before {
            let _ = before.map_or_else(|| fs::remove_file(&mark), |b| fs::write(&mark, b));
        }
        given.then(|| {
            self.max_mb.store(new, Ordering::Relaxed);
            new
        })
    }
}

/// This process and its ancestors: a request or a growing job never counts the jobs it lives inside (their ceiling
/// already holds it).
pub(crate) fn lineage() -> Vec<u32> {
    let mut l = admit_decide::ancestors(std::process::id(), &os::parents(), &os::start_time);
    l.push(std::process::id());
    l
}

impl Drop for Hold {
    fn drop(&mut self) {
        // First: memory still held is never taken out of the ledger.
        self.kernel.end();
        // The job's life lock (if the job still runs: Windows refuses the delete) is the kernel's: a later reader
        // removes the entry once the job is gone.
        remove_entry(&self.entry);
    }
}
