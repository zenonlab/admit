//! What a program asks of the door.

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
    /// Pages the job reads from FILES it maps (a model bigger than the memory asked), MB. RESERVED like `beside_mb`, when
    /// it asks and while it runs: the kernel can drop them, but a job that reads them again and again on a full machine
    /// freezes it. Linux charges them to the job's scope, whose limit is `max_mb` + `file_mb`: without it the job reads its file again and again inside its ceiling, with memory free
    /// beside it (2027-01-01: no answer in 222 s). Windows and macOS never charge them: nothing to do there.
    pub file_mb: u64,
}

impl Request<'_> {
    /// The request as the ADDITION sees it: its file pages are room it takes beside its ceiling.
    /// 🛑 The ONE place they enter the count (room asked, claim, ledger): NEVER leave them out because the kernel can
    /// drop them. 2027-01-01: left out, a 17 GB model started on a machine with no room for it.
    pub(crate) fn with_file_counted(&self) -> Self {
        Request { beside_mb: self.beside_mb.saturating_add(self.file_mb), ..self.clone() }
    }
}

/// Every field at its safe value, so a caller writes `Request { name, max_mb, ..Default::default() }` and a field
/// added later never breaks it. ⚠️ `wait` is TRUE here: a heavy job that cannot start waits, never fails at once
/// (the fleet's heavy-door gate refuses `wait: false`). `name` and `max_mb` are always the caller's to set.
impl Default for Request<'_> {
    fn default() -> Self {
        Request { name: "", max_mb: 0, min_mb: None, wait: true, windows_creation_flags: 0, beside_mb: 0, priority: 0, yields: false, wsl_unit: None, cores: None, cores_vars: &[], idle_stop: false, needs: &[], lease: false, file_mb: 0 }
    }
}
