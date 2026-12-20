//! admit: ONE memory door, compiled INTO every program that starts heavy work. Never a daemon, never a
//! process of its own: a function call that costs a few milliseconds when a job starts, then nothing.
//!
//! `admit::run` starts a job only if the ADDITION holds (see `admit_decide`): memory left covers what every
//! running job and every reserved process may still take, plus this job's ceiling, plus the human's floor.
//! The job then runs under a KERNEL hard limit of its ceiling (Windows: a job object; Linux: a systemd
//! scope's cgroup `MemoryMax`), so the addition stays true whatever it does: over its ceiling the kernel
//! stops IT, never the machine.
//!
//! Programs share the count through a ledger (one small file per running job) and one machine lock held
//! for the decision only (milliseconds). A dead job's file is dropped by the next reader: nothing to clean.
//!
//! ⚠️ NEVER a watcher thread, NEVER a poll loop: waiting for room blocks on the kernel's "process exited"
//! event of the jobs that hold it.
//! ⚠️ macOS has no per-job hard memory limit a user process can set: the addition holds there, the ceiling is
//! declared (`Job::ceiling_enforced` = false), never pretended.

use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};

pub use admit_decide::{Held, Refusal, Settings};
/// The pure decisions, for callers that size a job themselves (`admit` the program: learned ceilings).
pub use admit_decide as decide;

#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as os;
#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as os;

/// Why a job did not start.
#[derive(Debug)]
pub enum Error {
    /// The machine file is malformed (its path and the line).
    Settings(String),
    /// The addition does not hold, and nothing running could free room by ending (or `wait` was false).
    Refused(Refusal),
    /// The OS refused something (lock, ledger, spawn, job object), named.
    Os(String),
    /// The cores asked can never be given here (the minimum is above every usable core), or `wait` was false while
    /// jobs at least as important held them: every number said (DESIGN.md section 10).
    Cores(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Settings(e) => write!(f, "admit: machine file: {e}"),
            Error::Refused(r) => write!(f, "admit: REFUSED: {r}"),
            Error::Os(e) => write!(f, "admit: {e}"),
            Error::Cores(e) => write!(f, "admit: REFUSED: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// What the caller asks for.
#[derive(Clone, Debug)]
pub struct Request<'a> {
    /// Shown in refusals and in the ledger (e.g. "forge coquille").
    pub name: &'a str,
    /// The job's ceiling (MB): reserved whole at start, enforced by the kernel.
    pub max_mb: u64,
    /// `Some(min)`: the job takes whatever fits between `min` and `max_mb` (decided under the machine lock,
    /// `Hold::max_mb` says what it got); `None`: exactly `max_mb`.
    pub min_mb: Option<u64>,
    /// `true`: when refused while other jobs run, block until one of them ends, then decide again.
    pub wait: bool,
    /// Memory the job will take OUTSIDE its own processes, MB: what it writes to a RAM disk (whose driver
    /// holds that memory, out of the job's kernel ceiling). Counted whole in the addition and the ledger
    /// while the job runs, never enforced by admit (the caller bounds it, e.g. a disk floor). 0 = none.
    pub beside_mb: u64,
    /// How much the job matters (`Rank::priority`: 0 background, 1 builds, 2 what the human waits for). A
    /// waiting request of higher priority asks running jobs of lower priority that YIELD to give way, and the
    /// room it waits for is held against every less important request (its claim).
    pub priority: u8,
    /// `true`: the caller restarts this job when `Hold::asked_to_yield` says so (it loses only time). The
    /// caller MUST then look at it in its own watch turn (forge: every second) and stop the job.
    pub yields: bool,
    /// Windows only: creation flags the caller wants (e.g. BELOW_NORMAL_PRIORITY_CLASS); admit adds
    /// CREATE_SUSPENDED itself (the job is placed under its ceiling before its first instruction).
    pub windows_creation_flags: u32,
    /// Windows only: `Some("<distro>/<unit>")` when the job's real work runs in that systemd unit of a WSL
    /// distribution (e.g. a VM started through `wsl.exe`). Its use is then that unit's cgroup memory, read at
    /// each decision (`admit_decide::parse_wsl_unit`), never the few MB of `wsl.exe`: that memory is already
    /// out of « memory left » (the WSL pool), so counting the job as « may still take » all of it counted it
    /// twice. Unreadable = counted whole (the safe direction). Elsewhere = refused by `run`.
    pub wsl_unit: Option<&'a str>,
    /// The cores the job keeps busy, `Some((min, max))` (a build's job count, a render's threads): it gets what fits
    /// between them (`admit_decide::cores::cores_fit`, under the same lock as the memory), reads it in
    /// `ADMIT_CORES`, and the kernel weighs it by `priority` (never a hard cap: DESIGN.md section 10). `None` =
    /// undeclared: never waits for cores itself, and other requests count it as none (DESIGN.md section 10).
    pub cores: Option<(u32, u32)>,
    /// More variables that carry the cores given, for a program that reads its job count under its own name
    /// (`CARGO_BUILD_JOBS`, `OMP_NUM_THREADS`): the caller names them, admit knows none. Empty = `ADMIT_CORES` only.
    /// A name with `=` or NUL is refused before anything starts.
    pub cores_vars: &'a [&'a str],
    /// `true` (DESIGN.md section 12): when measured IDLE (`idle-window-s`, `idle-busy-pct`), any waiting request may
    /// ask it to stop, whatever the ranks, unless that request `needs` it. Its owner starts it again the day it
    /// is needed (a VM between benches, a model nobody asks). The caller MUST watch `Hold::asked_to_yield` as for
    /// `yields`. Off for the machine: `idle-stop no`.
    pub idle_stop: bool,
    /// Names of ledger jobs this request NEEDS (its VM, its disk lease): never asked to stop for it.
    pub needs: &'a [&'a str],
    /// `true`: a LEASE. `max_mb` is memory ALREADY held outside any process (a disk image in a RAM disk), so it is
    /// registered without waiting for room (it is already out of « memory left »), counted as held, and freed
    /// when the owner, asked to give way, releases it (`admit hold`).
    pub lease: bool,
}

/// Every field at its safe value, so a caller writes `Request { name, max_mb, ..Default::default() }` and a field
/// added later never breaks it. ⚠️ `wait` is TRUE here: a heavy job that cannot start waits, never fails at once
/// (the fleet's heavy-door gate refuses `wait: false`). `name` and `max_mb` are always the caller's to set.
impl Default for Request<'_> {
    fn default() -> Self {
        Request { name: "", max_mb: 0, min_mb: None, wait: true, windows_creation_flags: 0, beside_mb: 0, priority: 0, yields: false, wsl_unit: None, cores: None, cores_vars: &[], idle_stop: false, needs: &[], lease: false }
    }
}

/// A running job. Keep it while the child runs: dropping it ends the job's whole process tree on Windows
/// (KILL_ON_JOB_CLOSE, so a dead caller never leaves an orphan) and removes its ledger entry everywhere.
pub struct Job {
    child: Child,
    hold: Hold,
}

/// What a job holds besides its child: its ledger entry and its kernel ceiling. Dropping it removes the entry
/// and (Windows) closes the job, ending what is left of the tree. Kept apart from the `Child` so a caller can
/// wait for the child on one thread and watch the hold on another (`Job::into_parts`).
pub struct Hold {
    entry: PathBuf,
    ceiling: bool,
    max_mb: u64,
    cores: Option<u32>,
    pid: u32,
    kernel: os::Kernel,
}

impl Hold {
    /// `true` when the kernel enforces the ceiling (Windows, Linux with systemd); `false` on macOS or a Linux
    /// without systemd: the addition still held at start.
    pub fn ceiling_enforced(&self) -> bool {
        self.ceiling
    }
    /// The ceiling asked (MB).
    pub fn max_mb(&self) -> u64 {
        self.max_mb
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
        self.kernel.hit(self.pid, self.max_mb)
    }
    /// `Some(who)`: a more important job waits for the room this one holds (only for a job started with
    /// `yields`). The caller stops the job, drops this hold, then starts it again with `wait`: the door lets it
    /// back once the more important job no longer needs the room. A request whose asker died is void.
    /// Turns down the ask read by `asked_to_yield` (a lease whose release failed: its memory is still held, so it
    /// stays registered). The asker never asks the same job twice; another request may.
    pub fn decline_ask(&self) {
        let _ = fs::remove_file(yield_mark(&self.entry));
    }

    pub fn asked_to_yield(&self) -> Option<String> {
        let text = fs::read_to_string(yield_mark(&self.entry)).ok()?;
        let (asker, who) = text.trim_end().split_once(' ')?;
        let (pid, start) = admit_decide::parse_ledger_name(asker)?;
        // The asker waits with a claim it holds the life lock of: that lock decides first, never a guessed pid.
        admit_decide::entry_alive(asker_holds_claim(self.entry.parent()?, asker), || os::alive(pid, start)).then(|| who.to_string())
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        // The job's life lock (if the job still runs: Windows refuses the delete) is the kernel's: a later reader
        // removes the entry once the job is gone.
        remove_entry(&self.entry);
    }
}

/// The files beside a ledger entry (`<entry>.<mark>`): each dies WITH its entry, whoever removes it.
const MARKS: [&str; 4] = ["yield", "wsl", "lease", "needs"];

/// Removes an entry and every mark beside it. 🛑 The ONE way an entry goes (its Hold's end, a dead process): a
/// mark left behind outlives its job (2026-12-17: a `.lease` stayed after its entry was removed).
fn remove_entry(entry: &Path) {
    let _ = fs::remove_file(entry);
    for m in MARKS {
        let _ = fs::remove_file(entry.with_extension(m));
    }
}

/// `<entry>.wsl`: the WSL unit a job's memory lives in (`Request::wsl_unit`). A separate file, so a reader
/// built before it skips it (its name is no ledger name) and counts the job whole, as before: never a misread.
fn wsl_mark(entry: &Path) -> PathBuf {
    entry.with_extension("wsl")
}

/// `<entry>.lease`: the MB a lease holds outside any process (`Request::lease`). Written after the entry: a reader
/// in between counts the keeper as a plain job of `max_mb` (counted whole: the safe direction).
fn lease_mark(entry: &Path) -> PathBuf {
    entry.with_extension("lease")
}

/// `<entry>.needs`: the jobs this live job needs (`Request::needs`), one name per line. Read by EVERY waiting
/// request (`admit_decide::is_needed`): a job some live job needs is never asked to stop, whoever asks. A reader
/// that predates it skips the file (its name is no ledger name).
fn needs_mark(entry: &Path) -> PathBuf {
    entry.with_extension("needs")
}

/// The file through which a waiting job asks a running one to give way: `<entry>.yield`, holding the asker's
/// `<pid>-<start>` and name.
fn yield_mark(entry: &Path) -> PathBuf {
    entry.with_extension("yield")
}

/// A waiting request's claim (`<pid>-<start>.<n>.want`): removed when the request starts or gives up. Its LIFE
/// LOCK is held by this very process (`os::hold_own`): readers ask it, never guess from the pid (`entry_alive`).
struct Claim(Option<PathBuf>, Option<fs::File>);

impl Claim {
    /// Writes the claim through `write_entry` (a RENAME: 🛑 that is what wakes every waiter's `LedgerWatch`, a
    /// rewrite in place wakes none and a waiter sleeps on: door hung, 2026-12-17), then takes its life lock. A
    /// rewrite lets the lock go for that instant (a rename onto a held file is refused on Windows): a reader then
    /// judges the claim by its pid, as before the lock.
    fn write(&mut self, p: PathBuf, line: &str) -> io::Result<()> {
        self.1.take();
        write_entry(&p, line)?;
        self.1 = os::hold_own(&p).ok();
        self.0 = Some(p);
        Ok(())
    }
}

/// The file a caller names (`ADMIT_WAIT_REPORT`) to learn how long its jobs waited at the door: a bench takes that
/// time off its limit (a Linux caller under WSL adds it to WSLENV with `/p` for a Windows admit). Format: `admit_decide::wait_line`.
pub const WAIT_REPORT_VAR: &str = "ADMIT_WAIT_REPORT";

/// This request's two lines of the wait report: `wait` when it first waits, `done` when `run` returns (dropped).
/// No report named, or unwritable: nothing, the door's decision never depends on it.
struct WaitReport(Option<(PathBuf, String)>);

impl WaitReport {
    fn waiting(&mut self) {
        self.waiting_as(me());
    }

    fn waiting_as(&mut self, id: String) {
        if self.0.is_some() {
            return;
        }
        let Some(p) = std::env::var_os(WAIT_REPORT_VAR).filter(|v| !v.is_empty()).map(PathBuf::from) else { return };
        if append(&p, &admit_decide::wait_line(false, &id, unix_ms())).is_ok() {
            self.0 = Some((p, id));
        }
    }
}

/// A wait for room done OUTSIDE `run` (a caller that waits on its own: forge's arbiter, its make-room), declared in
/// the SAME report so a bench takes it off its limit too (2026-12-20: a bench step cut at 60 s, its build green, the
/// wait spent in forge's own loop reported nowhere). Opens when made, closes when dropped. `tag` keeps its id apart
/// from this process's own `run` waits. 🛑 The ONE writer of the report: a caller never appends a line itself.
pub struct Waiting(#[allow(dead_code, reason = "held for its Drop: the `done` line")] WaitReport);

/// Opens a declared wait (see `Waiting`); nothing when no report is named.
pub fn waiting(tag: &str) -> Waiting {
    let mut w = WaitReport(None);
    w.waiting_as(format!("{}-{tag}", me()));
    Waiting(w)
}

impl Drop for WaitReport {
    fn drop(&mut self) {
        if let Some((p, id)) = self.0.take() {
            let _ = append(&p, &admit_decide::wait_line(true, &id, unix_ms()));
        }
    }
}

fn append(p: &Path, line: &str) -> std::io::Result<()> {
    use std::io::Write;
    fs::OpenOptions::new().create(true).append(true).open(p)?.write_all(line.as_bytes())
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl Drop for Claim {
    fn drop(&mut self) {
        // The lock first: on Windows it refuses every delete, ours included.
        self.1.take();
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(p);
        }
    }
}

/// Live claims of other requests (dead ones removed): (MB, priority, name).
fn live_claims(dir: &Path, mine: Option<&Path>) -> Vec<(u64, u8, String)> {
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let path = e.path();
        if Some(path.as_path()) == mine {
            continue;
        }
        let Some(file) = path.file_name().and_then(|f| f.to_str()) else { continue };
        let Some((pid, start)) = admit_decide::parse_claim_name(file) else { continue };
        // 🛑 Its life lock decides first (`entry_alive`), like a job's entry: a live asker is never removed.
        if !admit_decide::entry_alive(os::entry_held(&path), || os::alive(pid, start)) {
            let _ = fs::remove_file(&path);
            continue;
        }
        if let Some(c) = fs::read_to_string(&path).ok().and_then(|t| admit_decide::parse_claim_line(&t)) {
            out.push(c);
        }
    }
    out
}

/// `Some(true)` when one of `asker`'s claims (`<asker>.<n>.want`) is held by its life lock; `None` otherwise (the
/// pid then decides).
fn asker_holds_claim(dir: &Path, asker: &str) -> Option<bool> {
    let prefix = format!("{asker}.");
    fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).any(|p| {
        p.file_name().and_then(|f| f.to_str()).is_some_and(|f| f.starts_with(&prefix) && f.ends_with(".want")) && os::entry_held(&p) == Some(true)
    }).then_some(true)
}

/// This process's identity as the ledger names it.
fn me() -> String {
    let pid = std::process::id();
    format!("{pid}-{}", os::start_time(pid).unwrap_or(0))
}

static CLAIMS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Job {
    pub fn child(&mut self) -> &mut Child {
        &mut self.child
    }
    pub fn id(&self) -> u32 {
        self.child.id()
    }
    /// See `Hold::ceiling_enforced`.
    pub fn ceiling_enforced(&self) -> bool {
        self.hold.ceiling
    }
    pub fn hold(&self) -> &Hold {
        &self.hold
    }
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }
    /// The child and the hold, apart. ⚠️ Keep the `Hold` until the child ended: dropping it early removes the
    /// job from the ledger (others would no longer count it) and, on Windows, ends its tree.
    pub fn into_parts(self) -> (Child, Hold) {
        (self.child, self.hold)
    }
}

/// The machine file's path: `ADMIT_MACHINE_CONF`, else Windows `%ProgramData%\admit\machine.conf`,
/// Unix `/etc/admit.conf`.
pub fn settings_path() -> PathBuf {
    if let Some(p) = std::env::var_os("ADMIT_MACHINE_CONF") {
        return PathBuf::from(p);
    }
    os::default_settings_path()
}

/// The machine file read; absent = the defaults, the floor sized on this machine's RAM
/// (`admit_decide::default_floor_mb`: an eighth, at most 3 GB), no reserve.
pub fn settings() -> Result<Settings, Error> {
    let p = settings_path();
    match fs::read_to_string(&p) {
        Ok(t) => admit_decide::parse_settings(&t).map_err(|e| Error::Settings(format!("{}: {e}", p.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            Ok(Settings { floor_mb: admit_decide::default_floor_mb(os::machine_memory().map(|(ram, _, _)| ram)), ..Settings::default() })
        }
        Err(e) => Err(Error::Settings(format!("{}: {e}", p.display()))),
    }
}

/// The kernel's watch on the ledger, set BEFORE its owner looks: a change written after `new` (an ask to give way
/// is a ledger write) is never missed, even one written before `wait`. 🛑 NEVER a fixed look again (2026-12-20: a
/// job looked once a second, a bench copy of rank 2 waited 568 ms for a compilation to give way).
pub struct LedgerWake(Option<os::LedgerWatch>);

impl LedgerWake {
    pub fn new() -> LedgerWake {
        LedgerWake::in_dir(&ledger_dir())
    }

    fn in_dir(dir: &Path) -> LedgerWake {
        LedgerWake(os::LedgerWatch::new(dir))
    }

    /// Blocks until the ledger changed since `new`, one of `pids` ends, or `most` passes (only the safety net
    /// for a watch the system could not give).
    pub fn wait(&self, pids: &[u32], most: std::time::Duration) {
        let _ = os::wait_any_exit(pids, self.0.as_ref(), Some(most));
    }
}

impl Default for LedgerWake {
    fn default() -> Self {
        LedgerWake::new()
    }
}

/// The ledger folder: `ADMIT_LEDGER`, else Windows `%ProgramData%\admit\ledger`, Linux `/dev/shm/admit`
/// (memory, shared by every user), macOS `/tmp/admit`.
pub fn ledger_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("ADMIT_LEDGER") {
        return PathBuf::from(p);
    }
    os::default_ledger_dir()
}

/// The folder of LEARNED peaks (`admit run --learn`): `ADMIT_LEARNED`, else Windows `%ProgramData%\admit\learned`,
/// Unix `/var/tmp/admit-learned` (kept across restarts, unlike the ledger). One small file per job name, a
/// number of MB: bounded by the names a machine uses, never by time (a few bytes each).
pub fn learned_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("ADMIT_LEARNED") {
        return PathBuf::from(p);
    }
    os::default_learned_dir()
}

/// The peak learned for `name` (MB); `None` = never measured, or a name refused by `learned_name_ok`.
pub fn read_learned(name: &str) -> Option<u64> {
    if !admit_decide::learned_name_ok(name) {
        return None;
    }
    fs::read_to_string(learned_dir().join(name)).ok()?.trim().parse().ok()
}

/// Keeps the peak learned for `name`, written whole (a temporary file renamed): a reader never sees half a number.
pub fn write_learned(name: &str, mb: u64) -> io::Result<()> {
    if !admit_decide::learned_name_ok(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("learned job name « {name} »: letters, digits, ._- only")));
    }
    let dir = learned_dir();
    fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!(".{name}.{}", std::process::id()));
    fs::write(&tmp, format!("{mb}\n"))?;
    fs::rename(&tmp, dir.join(name)).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// The machine for the planner: RAM, swap beyond RAM, memory left (MB). `None` = no box on this OS (macOS).
pub fn machine_memory() -> Option<(u64, u64, u64)> {
    os::machine_memory()
}

/// A battery is present (the `laptop` profile).
pub fn has_battery() -> bool {
    os::has_battery()
}

/// The system's part now (what no box of the user holds), MB.
pub fn system_now_mb() -> Option<u64> {
    os::system_now_mb()
}

/// What the user's processes hold now (the applications box's present use), MB.
pub fn session_now_mb() -> Option<u64> {
    os::session_now_mb()
}

/// The desktop shell's measured need (its peak), MB.
pub fn shell_need_mb() -> Option<u64> {
    os::shell_need_mb()
}

/// The desktop shell's process when the OS names one (Windows `GetShellWindow`); Linux: a cgroup, `None`.
pub fn shell_pid() -> Option<u32> {
    os::shell_pid()
}

/// A desktop session runs here (Windows: a shell window; Linux: a user's `session.slice`).
pub fn has_desktop() -> bool {
    #[cfg(windows)]
    {
        os::shell_pid().is_some()
    }
    #[cfg(unix)]
    {
        os::has_desktop()
    }
}

#[cfg(windows)]
pub use os::{AppsBox, LowMemory};
#[cfg(target_os = "linux")]
pub use os::{Pressure, set_slice};

/// The time-per-memory curve learned for `name` (DESIGN.md section 6), beside its peak: `<name>.curve`.
pub fn read_curve(name: &str) -> admit_decide::plan::Curve {
    if !admit_decide::learned_name_ok(name) {
        return admit_decide::plan::Curve::default();
    }
    fs::read_to_string(learned_dir().join(format!("{name}.curve"))).map(|t| admit_decide::plan::Curve::from_line(&t)).unwrap_or_default()
}

/// Keeps the curve of `name` (bounded: at most 16 points, `Curve::learn`), written whole.
pub fn write_curve(name: &str, c: &admit_decide::plan::Curve) -> io::Result<()> {
    if !admit_decide::learned_name_ok(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("learned job name « {name} »")));
    }
    let dir = learned_dir();
    fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!(".{name}.curve.{}", std::process::id()));
    fs::write(&tmp, c.to_line() + "\n")?;
    fs::rename(&tmp, dir.join(format!("{name}.curve")))
}

/// Memory the machine can still give, MB (Windows: min(commit left, RAM available); Linux: MemAvailable,
/// and commit left under strict overcommit; macOS: the kernel's available share). `None` = unreadable.
pub fn memory_left_mb() -> Option<u64> {
    os::memory_left_mb()
}

/// This process's ledger identity (`<pid>-<start>`), the prefix of its entries and claims. For tests that stage
/// a ledger state no public call reaches alone (a claim with no job to wait for); never needed by a program.
#[doc(hidden)]
pub fn ledger_identity() -> String {
    me()
}

/// Everything that may still grow right now: running jobs of the ledger and reserved processes present.
pub fn holders(settings: &Settings) -> Vec<Held> {
    held_from(&live_entries(&ledger_dir()), settings).0
}

/// A running job of the ledger, for a human or a tool asking what is still held.
#[derive(Clone, Debug, PartialEq)]
pub struct Running {
    pub name: String,
    pub pid: u32,
    pub priority: u8,
    pub yields: bool,
    /// Seconds since its entry was written (its start); `None` when the system cannot tell.
    pub age_s: Option<u64>,
    /// Cores it was given; `None` = undeclared (counted by the door as none).
    pub cores: Option<u32>,
    /// A LEASE (`admit hold`): memory declared, held outside any process, no work running.
    pub lease: bool,
}

/// The jobs running through the door now (dead entries removed), oldest pid first.
pub fn running() -> Vec<Running> {
    live_entries(&ledger_dir())
        .into_iter()
        .map(|(path, pid, e)| Running {
            name: e.name,
            pid,
            priority: e.rank.priority,
            yields: e.rank.yields,
            age_s: fs::metadata(&path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|d| d.as_secs()),
            cores: e.cores,
            lease: lease_mark(&path).exists(),
        })
        .collect()
}

/// The jobs the door already holds under their own kernel ceiling: (job name, promised MB). The sentinel never
/// boxes them a second time and keeps their promise out of the applications' room (DESIGN.md section 3).
pub fn door_jobs() -> Vec<(Option<String>, u64)> {
    live_entries(&ledger_dir()).into_iter().map(|(_, _, e)| (e.key.clone(), e.max_mb.saturating_add(e.beside_mb))).collect()
}

/// Asks running jobs to give `need_mb` back for a job of rank `asker` (the sentinel under memory pressure,
/// DESIGN.md section 5 step 3): only jobs that yield AND matter less, the least important first, then the one
/// that loses the least (its age), the fewest that make room (`plan::unload_choice`). Returns how many were
/// asked; 0 = nobody (none could make room, never a useless loss). The ask is the same mark `run` writes: a
/// job's owner sees it through `Hold::asked_to_yield` and starts again once the door lets it back.
pub fn ask_to_yield(need_mb: u64, asker: u8, who: &str) -> usize {
    let entries = live_entries(&ledger_dir());
    let runs: Vec<admit_decide::plan::Running> = entries
        .iter()
        .map(|(path, _, e)| admit_decide::plan::Running {
            rank: e.rank.priority,
            held_mb: e.max_mb.saturating_add(e.beside_mb),
            stop_cost_s: fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map_or(u64::MAX, |d| d.as_secs()),
            can_unload: e.rank.yields,
        })
        .collect();
    let Some(pick) = admit_decide::plan::unload_choice(need_mb, &runs, asker) else { return 0 };
    pick.iter().filter(|i| write_entry(&yield_mark(&entries[**i].0), &format!("{} {who}\n", me())).is_ok()).count()
}

/// Stops, through the kernel, every job asked to give way more than `grace_s` seconds ago that still runs
/// (DESIGN.md sections 8 and 12): its consent is never asked (`admit_decide::must_force`; a lease only by its
/// release command). Returns how many were stopped.
pub fn enforce_yield(grace_s: u64) -> usize {
    live_entries(&ledger_dir())
        .into_iter()
        .filter(|(path, _, _)| {
            let asked = fs::metadata(yield_mark(path)).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|d| d.as_secs());
            admit_decide::must_force(asked, grace_s, lease_mark(path).exists())
        })
        .filter(|(_, pid, e)| os::stop_job(*pid, e.key.as_deref()))
        .count()
}

/// The ledger jobs FIRST, in `entries` order (`run` names a job to ask by its index), then the reserves.
/// What every ledger job holds (in `entries` order, then the reserves), and each ledger job's processor time in ms
/// (`None` = unreadable: never called idle). The WSL units' memory AND processor time come from the SAME read.
fn held_from(entries: &[(PathBuf, u32, admit_decide::Entry)], settings: &Settings) -> (Vec<Held>, Vec<Option<u64>>) {
    let mut held = Vec::new();
    let mut cpu = Vec::new();
    // Jobs whose memory lives in a WSL unit: ALL read first, ONE wsl.exe per distribution (admit_decide::wsl_reads).
    let marks: Vec<Option<String>> = entries.iter().map(|(path, _, _)| fs::read_to_string(wsl_mark(path)).ok()).collect();
    let units: Vec<Option<(&str, &str)>> = marks.iter().map(|m| m.as_deref().and_then(admit_decide::parse_wsl_unit)).collect();
    let wanted: Vec<(&str, &str)> = units.iter().flatten().copied().collect();
    let mut measured: Vec<((String, String), (Option<u64>, Option<u64>))> = Vec::new();
    for (distro, us) in admit_decide::wsl_reads(&wanted) {
        let files: Vec<String> = us.iter().flat_map(|u| [admit_decide::wsl_unit_cgroup_file(u), admit_decide::wsl_unit_cpu_file(u)]).collect();
        let text = os::wsl_head(distro, &files);
        measured.extend(us.iter().zip(admit_decide::wsl_unit_reads(&us, &text)).map(|(u, r)| ((distro.to_string(), u.to_string()), r)));
    }
    for ((path, pid, entry), unit) in entries.iter().zip(&units) {
        let pid = *pid;
        cpu.push(match unit {
            Some((d, u)) => admit_decide::unit_read(&measured, d, u).1,
            None => os::job_cpu_ms(pid, entry.key.as_deref()),
        });
        // A lease holds memory outside any process: all of it already used (out of « memory left »), all of it
        // given back when released.
        if let Some(mb) = fs::read_to_string(lease_mark(path)).ok().as_deref().and_then(admit_decide::parse_lease) {
            held.push(Held { name: format!("{} (lease, pid {pid})", entry.name), max_mb: mb, used_mb: Some(mb) });
            continue;
        }
        // Its beside part is held whole: nothing tells how much of it the job already wrote.
        // A job whose memory lives in a WSL unit: that unit's cgroup memory (unreadable = None = counted whole).
        let used = match unit {
            Some((d, u)) => admit_decide::unit_read(&measured, d, u).0,
            None => os::job_used_mb(pid, entry.key.as_deref()),
        };
        held.push(Held { name: format!("{} (pid {pid})", entry.name), max_mb: entry.max_mb.saturating_add(entry.beside_mb), used_mb: used });
    }
    for (name, cap) in &settings.reserves {
        let used = os::processes_named(name);
        if used.is_empty() {
            continue;
        }
        // Several processes of the same name share ONE cap (a VM's helpers): their use adds up.
        let total: Option<u64> = used.iter().try_fold(0u64, |a, u| u.map(|v| a + v));
        held.push(Held { name: name.clone(), max_mb: *cap, used_mb: total });
    }
    (held, cpu)
}

/// Would a job of `max_mb` start now? (No lock taken: an answer for a human, never a promise.)
pub fn check(max_mb: u64) -> Result<(), Error> {
    let s = settings()?;
    admit_decide::admit(memory_left_mb(), &holders(&s), s.floor_mb, max_mb).map_err(refused)
}

/// THE way a refusal leaves the door: it names the biggest programs outside it, read now (only when refusing:
/// the path that starts a job never pays for the process list). ⚠️ NEVER `Error::Refused(r)` bare (test
/// `every_refusal_names_who_holds_the_memory_outside`): 2026-12-13, a refusal with nothing of the door's own held
/// named no one, and what held 7 GB was gone before anyone could look.
fn refused(mut r: admit_decide::Refusal) -> Error {
    r.outside = admit_decide::biggest_by_name(os::every_process_mb(), 3);
    Error::Refused(r)
}

/// How often a request waiting for memory held OUTSIDE the door reads the machine again.
/// DECLARED time (indecidable, never a guess): no OS tells "N MB came back". Windows' memory resource
/// notifications fire at the system's own fixed thresholds, Linux PSI triggers on pressure RISING, macOS'
/// memory pressure source on levels: none on an amount freed by a program that keeps running (a browser closing
/// tabs). A door job's end and a ledger change still wake the request at once, from the kernel.
/// One reading costs one counter read (no process list: that is read only when refusing).
pub const OUTSIDE_RECHECK: std::time::Duration = std::time::Duration::from_secs(2);

/// Starts `program` (configured by `configure`: arguments, environment, folder, stdio) only if the addition
/// holds, under a kernel hard limit of `req.max_mb`.
/// ⚠️ `configure` MUST NOT set Windows creation flags (use `req.windows_creation_flags`): admit needs
/// CREATE_SUSPENDED to place the child in its job before it runs.
pub fn run(req: &Request, program: impl AsRef<OsStr>, configure: impl FnOnce(&mut Command)) -> Result<Job, Error> {
    if cfg!(windows) && admit_decide::wsl_job_unnamed(&program.as_ref().to_string_lossy(), req.wsl_unit) {
        return Err(Error::Os(format!(
            "REFUSED: {} runs its work in WSL: name the unit its memory lives in (Request::wsl_unit, --wsl-unit <distro>/<unit>), or the door counts it twice",
            program.as_ref().to_string_lossy()
        )));
    }
    if let Some(u) = req.wsl_unit {
        if !cfg!(windows) {
            return Err(Error::Os(format!("wsl unit {u}: only for a job started from Windows (elsewhere its own ceiling already counts it)")));
        }
        if admit_decide::parse_wsl_unit(u).is_none() {
            return Err(Error::Os(format!("wsl unit « {u} »: expected <distro>/<unit>, letters, digits, « . _ - » only")));
        }
    }
    let settings = settings()?;
    let dir = ledger_dir();
    os::make_ledger_dir(&dir).map_err(|e| Error::Os(format!("ledger {}: {e}", dir.display())))?;
    let mut configure = Some(configure);
    let mut claim = Claim(None, None);
    let mut report = WaitReport(None);
    // The machine unread: a profile written in machine.conf still applies (`Settings::policy_for`).
    let one_at_a_time = settings.policy_for(machine_memory().map(|m| m.0), has_battery(), has_desktop()).is_some_and(|p| p.one_heavy_at_a_time);
    // Running jobs this request asked to give way (their marks are withdrawn if it starts without them).
    let mut asked: Vec<PathBuf> = Vec::new();
    // NOTHING HOLDS THE ROOM FOREVER (2026-12-20): asked jobs this request already stopped through the kernel.
    let mut forced: Vec<PathBuf> = Vec::new();
    let grace_s = settings.policy(admit_decide::plan::Profile::Desktop).map_or(admit_decide::plan::Policy::of(admit_decide::plan::Profile::Desktop).yield_grace_s, |p| p.yield_grace_s);
    // Idle measurement (DESIGN.md section 12): each opted-in job's first sample of this window (unix ms, cpu ms).
    let mut samples: std::collections::HashMap<PathBuf, (u64, u64)> = std::collections::HashMap::new();
    let began = std::time::Instant::now();
    let mut reported = std::time::Instant::now();
    // The « outside only » mark of the claim written (`None` = no claim written yet).
    let mut claim_outside: Option<bool> = None;
    // This process and its ancestors: never counted, waited for or asked to yield (their ceiling holds this request).
    let mut lineage = admit_decide::ancestors(std::process::id(), &os::parents(), &os::start_time);
    lineage.push(std::process::id());
    loop {
        let lock = os::MachineLock::take(&dir).map_err(|e| Error::Os(format!("machine lock: {e}")))?;
        if let Some(bad) = req.cores_vars.iter().find(|v| v.is_empty() || v.contains(['=', '\0'])) {
            return Err(Error::Cores(format!("{}: {bad:?} cannot name an environment variable", req.name)));
        }
        let entries: Vec<_> = live_entries(&dir).into_iter().filter(|(_, pid, _)| !lineage.contains(pid)).collect();
        // CORES first, same lock, same ledger reading (DESIGN.md section 10: one door, never two judges).
        // ⚠️ Nested (this process runs inside a door job that holds cores, its ADMIT_CORES inherited): the parent's
        // cores, never waited for (it would wait for its own parent: forever), never counted twice in the ledger.
        let inherited = std::env::var(CORES_VAR).ok().and_then(|v| v.trim().parse::<u32>().ok());
        let nested = req.cores.and_then(|(_, max)| admit_decide::cores::nested_cores(inherited, max));
        let given = match req.cores {
            None => None,
            Some(_) if nested.is_some() => nested,
            Some((min, max)) => {
                let busy: Vec<admit_decide::cores::CoresHeld> = entries
                    .iter()
                    .map(|(_, pid, e)| admit_decide::cores::CoresHeld { name: format!("{} (pid {pid})", e.name), cores: e.cores, priority: e.rank.priority })
                    .collect();
                match admit_decide::cores::cores_fit(machine_cores(), settings.reserve_cores, &busy, req.priority, min, max) {
                    admit_decide::cores::CoreFit::Given(n) => Some(n),
                    admit_decide::cores::CoreFit::Impossible { usable, min } => {
                        return Err(Error::Cores(format!("{} asks at least {min} cores, a job of this machine gets {usable} at most (reserve-cores keeps the rest)", req.name)));
                    }
                    admit_decide::cores::CoreFit::Wait { usable, held, biggest } => {
                        let who = biggest.map(|(n, c)| format!(", the most by {n}: {c}")).unwrap_or_default();
                        if !req.wait {
                            return Err(Error::Cores(format!("{} asks at least {min} cores: jobs as important hold {held} of {usable}{who}", req.name)));
                        }
                        // THE TRINITY, rule 3: the same limit as a wait for memory, the same words first.
                        if admit_decide::wait_over(settings.wait_limit_s, began.elapsed().as_millis()) {
                            let s = began.elapsed().as_secs();
                            return Err(Error::Cores(format!("{}{s} s of waiting (wait-limit-s: never an endless wait): {} asks at least {min} cores: jobs as important hold {held} of {usable}{who}", admit_decide::GAVE_UP, req.name)));
                        }
                        // Only jobs at least as important hold what this one waits for: their end, or a ledger change,
                        // wakes it (the kernel, never a timer).
                        let waitable: Vec<u32> = entries.iter().filter(|(_, _, e)| e.rank.priority >= req.priority).map(|(_, pid, _)| *pid).collect();
                        let watch = os::LedgerWatch::new(&dir);
                        drop(lock);
                        report.waiting();
                        let limit = std::time::Duration::from_millis(admit_decide::until_limit_ms(settings.wait_limit_s, began.elapsed().as_millis()));
                        os::wait_any_exit(&waitable, watch.as_ref(), Some(limit)).map_err(|e| Error::Os(format!("waiting for cores: {e}")))?;
                        continue;
                    }
                }
            }
        };
        let (mut held, cpu) = held_from(&entries, &settings);
        let door_held: Vec<Held> = held[..entries.len().min(held.len())].to_vec();
        // The room more important waiting requests were promised is held too: a job that gave way, or a
        // newcomer, never takes it first.
        let above = admit_decide::claims_above(req.priority, &live_claims(&dir, claim.0.as_deref()));
        // A more important request waits: its claim goes when it starts or gives up, a change worth waiting for.
        let claimed = !above.is_empty();
        held.extend(above);
        // Profile `small` (one heavy job at a time: two jobs thrashing each other on a small machine finish later
        // than one after the other, DESIGN.md section 5): any running job holds the whole room, so this one
        // waits for it like for any holder.
        if one_at_a_time && !entries.is_empty() {
            held.push(Held { name: "one heavy job at a time (profile small)".into(), max_mb: u64::MAX / 4, used_mb: Some(0) });
        }
        let left = memory_left_mb();
        // The beside part is fixed: what is left for the ceiling is the room minus it.
        let room = left.map(|l| l.saturating_sub(req.beside_mb));
        let want = req.min_mb.map_or(req.max_mb, |min| admit_decide::fit(room, &held, settings.floor_mb, min, req.max_mb));
        let sized = Request { max_mb: want, cores: given.map(|n| (n, n)), ..req.clone() };
        let req = &sized;
        // A lease asks no room and is admitted whatever the room (`admit_request`): its memory is already taken.
        let asks = if req.lease { 0 } else { req.max_mb.saturating_add(req.beside_mb) };
        match admit_decide::admit_request(left, &held, settings.floor_mb, asks, req.lease) {
            Ok(()) => {
                let (mut cmd, plan) = os::command(req, program.as_ref());
                (configure.take().expect("configure used once"))(&mut cmd);
                tell_ceiling(&mut cmd, req.max_mb, given, req.cores_vars);
                // The entry's LIFE LOCK goes to the job itself (`admit_decide::entry_alive`): prepared before the spawn
                // (Unix: an inherited descriptor), handed when the entry is written.
                let life = os::life_before(&dir, &mut cmd);
                let (child, kernel, key, ceiling) = os::spawn(cmd, plan, req).map_err(Error::Os)?;
                let start = os::start_time(child.id()).unwrap_or(0);
                let entry = dir.join(format!("{}-{start}", child.id()));
                let line = admit_decide::ledger_line(req.max_mb, req.beside_mb, &key, admit_decide::Rank { priority: req.priority, yields: req.yields || req.idle_stop, idle_stop: req.idle_stop }, if nested.is_some() { None } else { given }, req.name);
                // Written BEFORE the lock is released: no other door can decide without counting this job.
                if let Err(e) = os::write_entry_alive(life, &entry, &line, &child) {
                    drop(kernel);
                    return Err(Error::Os(format!("ledger entry {}: {e}", entry.display())));
                }
                // AFTER the entry: a reader in between counts the job whole (safe), never a mark without entry.
                if let Some(u) = req.wsl_unit {
                    // Plain write (never write_entry: its `.tmp` would share a name with the entry's). A torn read
                    // fails to parse = counted whole, the safe direction.
                    let _ = fs::write(wsl_mark(&entry), u);
                }
                if req.lease {
                    let _ = fs::write(lease_mark(&entry), req.max_mb.to_string());
                }
                if !req.needs.is_empty() {
                    let _ = fs::write(needs_mark(&entry), req.needs.iter().map(|n| format!("{n}\n")).collect::<String>());
                }
                // Room came without them: the jobs still asked keep running.
                for m in asked.iter().map(|e| yield_mark(e)) {
                    let _ = fs::remove_file(m);
                }
                drop(claim);
                drop(lock);
                let pid = child.id();
                return Ok(Job { child, hold: Hold { entry, ceiling, max_mb: req.max_mb, cores: given, pid, kernel } });
            }
            Err(refusal) => {
                let waitable: Vec<u32> = entries.iter().map(|(_, pid, _)| *pid).collect();
                let machine = os::machine_memory().map(|(ram, swap, _)| ram.saturating_add(swap));
                let next = admit_decide::next(req.wait, waitable.len(), claimed, left, machine, settings.floor_mb, asks);
                if next == admit_decide::Next::Refuse {
                    return Err(refused(refusal));
                }
                // THE TRINITY, rule 3 (2026-12-20): past `wait-limit-s` the WAITER gives up, named, and its claim
                // goes with it (dropped on return): whoever holds the room keeps it. ⚠️ NEVER an endless wait.
                if admit_decide::wait_over(settings.wait_limit_s, began.elapsed().as_millis()) {
                    let mut r = refusal;
                    r.gave_up_after_s = Some(began.elapsed().as_secs());
                    return Err(refused(r));
                }
                // Less important jobs that yield are asked to give way, the fewest that make room (pure:
                // admit_decide::yield_plan); held lists the ledger jobs first, in `entries` order.
                // Idle: measured by the kernel's processor time over `idle-window-s`, for EVERY job (DESIGN.md
                // section 12, 2026-12-20: never the job's own consent, never a job spared by name).
                // `next_look` = when an undecided one can be decided (the wait wakes then).
                let now = unix_ms();
                let window_ms = settings.idle_window_s.saturating_mul(1000);
                let mut next_look: Option<u64> = None;
                // One step per ledger job, `None` = unreadable (never stopped as idle).
                let mut steps: Vec<Option<admit_decide::IdleStep>> = Vec::with_capacity(entries.len());
                for (i, (path, _, _)) in entries.iter().enumerate() {
                    steps.push(None);
                    let step = cpu.get(i).copied().flatten().map(|c| admit_decide::idle_step(samples.get(path).copied(), (now, c), window_ms, settings.idle_busy_pct));
                    if let Some(s) = &step {
                        samples.insert(path.clone(), s.first);
                    }
                    // Unreadable NOW is read again after a window (pure: idle_look), never forgotten.
                    if let Some(ms) = admit_decide::idle_look(step.as_ref(), window_ms) {
                        next_look = Some(next_look.map_or(ms, |n| n.min(ms)));
                    }
                    steps[i] = step;
                }
                // Needs of every LIVE job (read each turn: a needer may start or end while this request waits); a
                // needer held past `hold-limit-s` protects nothing more (admit_decide::claims).
                let live_needs: Vec<Vec<String>> = entries
                    .iter()
                    .map(|(p, _, _)| {
                        let needs = fs::read_to_string(needs_mark(p)).map(|t| admit_decide::parse_needs(&t)).unwrap_or_default();
                        admit_decide::claims(needs, admit_decide::overtime(settings.hold_limit_s, held_ms(p)))
                    })
                    .collect();
                let candidates: Vec<admit_decide::Candidate> = entries
                    .iter()
                    .enumerate()
                    .filter_map(|(i, (path, _, e))| {
                        let born = path.file_name()?.to_str().and_then(admit_decide::parse_ledger_name)?.1;
                        let overtime = admit_decide::overtime(settings.hold_limit_s, held_ms(path));
                        Some(admit_decide::Candidate { held: i, rank: e.rank, born, idle: steps[i].is_some_and(|s| s.idle), needed: admit_decide::is_needed(&e.name, &[], &live_needs), own: req.needs.contains(&e.name.as_str()), overtime })
                    })
                    .collect();
                let want = asks;
                if let Some(plan) = admit_decide::yield_plan(left, &held, settings.floor_mb, want, req.priority, &candidates) {
                    for i in plan {
                        let entry = &entries[i].0;
                        // 🛑 Written ONCE per job: every ledger write wakes every waiter (LedgerWatch); rewriting it at
                        // each turn would make two waiters wake each other forever.
                        if !asked.contains(entry) && write_entry(&yield_mark(entry), &format!("{} {}\n", me(), req.name)).is_ok() {
                            asked.push(entry.clone());
                        }
                    }
                }
                // NOTHING WAITS ON A JOB'S GOOD WILL (2026-12-20): an asked job still there past its grace is stopped
                // HERE, by the kernel (its job object, its systemd scope), never left to its owner. Once per job.
                let mut next_force: Option<u64> = None;
                for (path, pid, e) in &entries {
                    let (was_asked, was_forced) = (asked.contains(path), forced.contains(path));
                    let asked_s = fs::metadata(yield_mark(path)).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|d| d.as_secs());
                    match admit_decide::force_step(was_asked, was_forced, asked_s, grace_s, lease_mark(path).exists()) {
                        admit_decide::Force::Now => {
                            forced.push(path.clone());
                            let done = os::stop_job(*pid, e.key.as_deref());
                            eprintln!("admit: {}: {} asked {} s ago did not give way: {}", req.name, e.name, asked_s.unwrap_or(0), if done { "STOPPED by the door" } else { "could NOT be stopped (named, not hidden)" });
                        }
                        admit_decide::Force::In(ms) => next_force = Some(next_force.map_or(ms, |n| n.min(ms))),
                        admit_decide::Force::Nothing => {}
                    }
                }
                // The first job to become overtime: the wait wakes then (never sleeps past a stoppable job).
                let next_over = entries.iter().filter_map(|(p, _, _)| admit_decide::until_overtime(settings.hold_limit_s, held_ms(p))).min();
                // BACKFILL (DESIGN.md section 12): waiting only for memory OUTSIDE the door, this claim holds back no
                // smaller request that fits now. Rewritten only when that changes (every write wakes every waiter).
                let outside_only = settings.backfill && admit_decide::door_cannot_help(left, &door_held, settings.floor_mb, want);
                if admit_decide::claim_rewrite(claim_outside, outside_only) {
                    let p = claim.0.clone().unwrap_or_else(|| dir.join(format!("{}.{}.want", me(), CLAIMS.fetch_add(1, std::sync::atomic::Ordering::Relaxed))));
                    claim.write(p.clone(), &admit_decide::claim_line(want, req.priority, req.name, outside_only)).map_err(|e| Error::Os(format!("claim {}: {e}", p.display())))?;
                    claim_outside = Some(outside_only);
                }
                // Never a silent wait: every `wait-report-s`, what it waits for and who holds the room.
                let every = std::time::Duration::from_secs(settings.wait_report_s);
                if admit_decide::report_due(settings.wait_report_s, reported.elapsed().as_millis(), began.elapsed().as_millis()) {
                    eprintln!("{}", admit_decide::waiting_report(req.name, want, began.elapsed().as_secs(), &refusal));
                    reported = std::time::Instant::now();
                }
                // 🛑 Watched BEFORE the lock is dropped: a claim removed in between is still seen, never missed.
                let watch = os::LedgerWatch::new(&dir);
                let outside = admit_decide::waits_outside(next, outside_only);
                if watch.is_none() && waitable.is_empty() && !outside {
                    return Err(refused(refusal));
                }
                drop(lock);
                report.waiting();
                // Any end re-decides (the kernel wakes us): an asked job, any other that freed room, or a ledger
                // change (a claim gone: the more important request started or gave up). Held OUTSIDE the door:
                // also re-decided every OUTSIDE_RECHECK (see there: no kernel says "N MB came back").
                let mut recheck = outside.then_some(OUTSIDE_RECHECK);
                // An idle job not yet decided, or the next report: woken then too (declared, DESIGN.md section 12).
                let mut also = |d: std::time::Duration| recheck = Some(recheck.map_or(d, |r| r.min(d)));
                also(std::time::Duration::from_millis(admit_decide::until_limit_ms(settings.wait_limit_s, began.elapsed().as_millis())));
                for ms in [next_look, next_force, next_over].into_iter().flatten() {
                    also(std::time::Duration::from_millis(ms));
                }
                if settings.wait_report_s > 0 {
                    also(every.saturating_sub(reported.elapsed()).max(std::time::Duration::from_secs(1)));
                }
                os::wait_any_exit(&waitable, watch.as_ref(), recheck).map_err(|e| Error::Os(format!("waiting for room: {e}")))?;
            }
        }
    }
}

/// The variable a job reads to learn the ceiling it was given (MB): a job that runs its work somewhere the
/// kernel ceiling does not reach (a VM, WSL, a container) applies the SAME number there.
pub const CEILING_VAR: &str = "ADMIT_CEILING_MB";

/// The variable a job reads to learn how many cores it was given (`Request::cores`): its job count (cargo
/// `-j`, render threads, a VM's processors). Absent when the request declared none.
pub const CORES_VAR: &str = "ADMIT_CORES";

/// The machine's logical cores as the OS gives them to this process (affinity and cgroup limits included);
/// `None` when it cannot say (then a job gets its minimum, never a refusal for a number nobody read).
pub fn machine_cores() -> Option<u32> {
    std::thread::available_parallelism().ok().and_then(|n| u32::try_from(n.get()).ok())
}

/// Gives the child its ceiling in `ADMIT_CEILING_MB` and its cores in `ADMIT_CORES`. Windows: the names are also
/// added to WSLENV, the list WSL carries from Windows to Linux processes (Microsoft, "Share environment variables
/// between Windows and WSL"), so a WSL child sees them too; WSLENV set by `configure` is extended, never replaced.
fn tell_ceiling(cmd: &mut Command, ceiling_mb: u64, cores: Option<u32>, cores_vars: &[&str]) {
    cmd.env(CEILING_VAR, ceiling_mb.to_string());
    let mut names = vec![CEILING_VAR];
    if let Some(n) = cores {
        for name in std::iter::once(&CORES_VAR).chain(cores_vars) {
            cmd.env(name, n.to_string());
            names.push(*name);
        }
    }
    if cfg!(windows) {
        let set = cmd.get_envs().find(|(k, _)| *k == "WSLENV").and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()));
        let mut cur = set.or_else(|| std::env::var("WSLENV").ok()).unwrap_or_default();
        for name in names {
            if !cur.split(':').any(|e| e.split('/').next() == Some(name)) {
                cur = if cur.is_empty() { name.to_string() } else { format!("{cur}:{name}") };
            }
        }
        cmd.env("WSLENV", cur);
    }
}

/// How long a ledger job has held its entry (ms): the entry file's age, written ONCE at admission (never
/// rewritten: marks live beside it). `None` = unreadable (then never judged overtime).
fn held_ms(entry: &Path) -> Option<u128> {
    fs::metadata(entry).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|d| d.as_millis())
}

fn write_entry(path: &Path, line: &str) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, line)?;
    fs::rename(&tmp, path)
}

/// Ledger entries whose job still lives: its life lock held, else same pid AND same start (`admit_decide::entry_alive`);
/// dead or torn ones are removed.
fn live_entries(dir: &Path) -> Vec<(PathBuf, u32, admit_decide::Entry)> {
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let path = e.path();
        let Some(file) = path.file_name().and_then(|f| f.to_str()) else { continue };
        // A mark left by a dead job whose entry an older reader removed (it knew fewer marks): removed with it.
        let ext = path.extension().and_then(|x| x.to_str()).unwrap_or("");
        // A provisional life lock (Unix, `os::life_before`) nobody holds: its writer died before naming it.
        if ext == "newlife" {
            if os::entry_held(&path) == Some(false) {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        if MARKS.contains(&ext) && !path.with_extension("").exists() {
            let _ = fs::remove_file(&path);
            continue;
        }
        let Some((pid, start)) = admit_decide::parse_ledger_name(file) else { continue };
        let entry = fs::read_to_string(&path).ok().and_then(|t| admit_decide::parse_ledger_line(&t));
        match entry {
            Some(entry) if admit_decide::entry_alive(os::entry_held(&path), || os::alive(pid, start)) => out.push((path, pid, entry)),
            _ => remove_entry(&path),
        }
    }
    out.sort_by_key(|(_, pid, _)| *pid);
    out
}

#[cfg(test)]
mod mark_tests {
    use super::*;

    fn folder(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("admit-marks-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn every_mark_dies_with_its_entry_and_an_orphan_mark_is_swept() {
        let d = folder("die");
        let entry = d.join("4000000000-1");
        fs::write(&entry, "x").unwrap();
        for m in [yield_mark(&entry), wsl_mark(&entry), lease_mark(&entry), needs_mark(&entry)] {
            fs::write(m, "x").unwrap();
        }
        remove_entry(&entry);
        assert_eq!(fs::read_dir(&d).unwrap().count(), 0, "a mark outlived its entry");
        // 2026-12-17: a `.lease` left alone by a reader that knew only `.wsl`; the next reader sweeps every kind.
        for m in MARKS {
            fs::write(d.join(format!("4000000000-2.{m}")), "x").unwrap();
        }
        assert!(live_entries(&d).is_empty());
        assert_eq!(fs::read_dir(&d).unwrap().count(), 0, "an orphan mark stayed");
        let _ = fs::remove_dir_all(&d);
    }

    /// 2026-12-17: the fake PC lease's entry vanished while its process lived. The entry's life lock is held by the
    /// JOB: while it runs the entry lives whatever its name's pid says (here a pid no process has) and nobody deletes
    /// it (Windows); once the job exits the lock is gone (its owner still here) and the next reader removes it.
    #[test]
    fn an_entry_lives_exactly_as_long_as_its_job_holds_its_life_lock() {
        let d = folder("life");
        let entry = d.join("4000000000-3");
        let line = admit_decide::ledger_line(64, 0, "-", admit_decide::Rank { priority: 0, yields: false, idle_stop: false }, None, "life test");
        // A job that lives until its stdin closes.
        let mut cmd = if cfg!(windows) { Command::new("cmd") } else { Command::new("cat") };
        if cfg!(windows) {
            cmd.args(["/d", "/c", "more"]);
        }
        cmd.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null());
        let life = os::life_before(&d, &mut cmd);
        let mut child = cmd.spawn().unwrap();
        os::write_entry_alive(life, &entry, &line, &child).unwrap();
        assert_eq!(os::entry_held(&entry), Some(true), "the running job does not hold its entry's life lock");
        assert_eq!(live_entries(&d).len(), 1, "a held entry was judged dead by its pid");
        #[cfg(windows)]
        assert!(fs::remove_file(&entry).is_err(), "a held entry could be deleted");
        drop(child.stdin.take());
        child.wait().unwrap();
        assert_eq!(os::entry_held(&entry), Some(false), "the lock outlived its job");
        assert!(live_entries(&d).is_empty());
        assert!(!entry.exists(), "a dead entry stayed");
        assert_eq!(fs::read_dir(&d).unwrap().count(), 0, "a provisional life file stayed");
        let _ = fs::remove_dir_all(&d);
    }

    /// A waiting request's claim lives as long as ITS process holds the claim's life lock, whatever the pid in its
    /// name says; rewritten (renamed into place, the lock taken again), it stays one live claim; dropped, it goes.
    #[test]
    fn a_claim_lives_as_long_as_its_asker_holds_its_life_lock() {
        let d = folder("claim");
        let p = d.join("4000000000-4.0.want");
        let mut c = Claim(None, None);
        c.write(p.clone(), &admit_decide::claim_line(64, 1, "claim test", false)).unwrap();
        assert_eq!(os::entry_held(&p), Some(true), "the asker does not hold its claim's life lock");
        assert_eq!(live_claims(&d, None).len(), 1, "a held claim was judged dead by its pid");
        #[cfg(windows)]
        assert!(fs::remove_file(&p).is_err(), "a held claim could be deleted");
        c.write(p.clone(), &admit_decide::claim_line(128, 1, "claim test", false)).unwrap();
        assert_eq!(live_claims(&d, None).first().map(|c| c.0), Some(128), "the rewritten claim was lost or kept its old text");
        // A job asked to yield by this asker (named by a pid no process has) hears it while the claim is held.
        assert_eq!(asker_holds_claim(&d, "4000000000-4"), Some(true), "the asker's held claim was not found");
        assert_eq!(asker_holds_claim(&d, "4000000000-5"), None, "another asker's claim was taken for this one");
        drop(c);
        assert!(!p.exists(), "a dropped claim stayed");
        assert_eq!(asker_holds_claim(&d, "4000000000-4"), None, "a dropped claim still answers for its asker");
        let _ = fs::remove_dir_all(&d);
    }

    /// The OS's process list gives the same start as opening the process: the one a refused reader trusts.
    #[cfg(windows)]
    #[test]
    fn the_process_list_reads_the_same_start_as_opening() {
        let me = std::process::id();
        assert!(os::listed_start(me).is_some());
        assert_eq!(os::listed_start(me), os::start_time(me));
        assert_eq!(os::listed_start(u32::MAX - 3), None);
    }
}

#[cfg(test)]
mod refusal_tests {
    /// Every refusal of this crate leaves through `refused`, which names who holds the memory outside the door.
    #[test]
    fn every_refusal_names_who_holds_the_memory_outside() {
        let src = include_str!("lib.rs");
        // Up to the module itself, whatever the line ends (a Windows checkout is CRLF: CI red 2026-12-17).
        let body = src.find("mod refusal_tests").map_or(src, |i| &src[..i]);
        let bare: Vec<&str> = body
            .lines()
            .filter(|l| l.contains("Error::Refused(") && !l.trim_start().starts_with("//"))
            .filter(|l| !l.contains("Error::Refused(r) => write!") && l.trim() != "Error::Refused(r)")
            .collect();
        assert!(bare.is_empty(), "a refusal leaves without naming the memory outside the door: {bare:?}");
        assert!(body.contains("r.outside = admit_decide::biggest_by_name(os::every_process_mb(), 3);"));
    }

    /// The machine's process list is readable here: a refusal can name someone.
    #[test]
    fn the_process_list_names_this_test() {
        let all = super::os::every_process_mb();
        if cfg!(target_os = "macos") {
            assert!(all.is_empty());
        } else {
            assert!(all.len() > 1 && all.iter().any(|(_, mb)| *mb > 0), "{all:?}");
        }
    }
}

#[cfg(test)]
mod gone_tests {
    /// 19/12/2026 (CI door case 12 hung 120 s on Linux): a request waiting on a job that ended BEFORE its wait began,
    /// beside a ledger nobody changes again, wakes at once: an awaited pid already gone IS the end it waits for.
    /// Sabotage: the gone pid filtered out in silence (the former code): the wait never returns, red at the bound.
    /// Windows: red on windows-latest while only error 87 meant gone; this very call answers 6 for an exited pid.
    #[test]
    fn a_job_already_gone_wakes_the_wait_at_once() {
        let me = std::env::current_exe().unwrap();
        let mut c = std::process::Command::new(&me).arg("--list").stdout(std::process::Stdio::null()).spawn().unwrap();
        let pid = c.id();
        assert!(c.wait().unwrap().success());
        // Windows: the child's handle keeps the process object alive (OpenProcess would succeed, signaled);
        // dropped here, the pid is truly gone as on Linux after the reap.
        drop(c);
        let dir = std::env::temp_dir().join(format!("admit-gone-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let d = dir.clone();
        std::thread::spawn(move || {
            let watch = super::os::LedgerWatch::new(&d);
            let _ = tx.send(super::os::wait_any_exit(&[pid], watch.as_ref(), None));
        });
        // DECLARED bound: the wake is immediate; 10 s only tells a hang from a slow runner.
        let r = rx.recv_timeout(std::time::Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(matches!(r, Ok(Ok(()))), "a wait on a job already gone never woke: {r:?}");
    }
    /// 2026-12-20: an ask to give way was seen at a once-a-second look (568 ms waited by a bench copy). A ledger
    /// write wakes the wait at once, even one written between the watch and the wait (no gap to miss it in).
    #[test]
    fn a_ledger_write_wakes_the_owner_at_once_never_a_fixed_look() {
        let dir = std::env::temp_dir().join(format!("admit-wake-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let long = std::time::Duration::from_secs(20);
        let early = super::LedgerWake::in_dir(&dir);
        std::fs::write(dir.join("1-1.yield"), "2-2 asker").unwrap();
        let t = std::time::Instant::now();
        early.wait(&[], long);
        // DECLARED bound: the wake is immediate; 5 s only tells it from the 20 s safety net.
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "a write before the wait was missed");
        let late = super::LedgerWake::in_dir(&dir);
        let d = dir.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200)); // DECLARED time: the write comes during the wait
            std::fs::write(d.join("3-3.yield"), "4-4 asker").unwrap();
        });
        let t = std::time::Instant::now();
        late.wait(&[], long);
        let took = t.elapsed();
        writer.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(took < std::time::Duration::from_secs(5), "a ledger write did not wake the wait: {took:?}");
    }
}
