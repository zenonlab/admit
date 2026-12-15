//! admit's PURE decisions: the addition, the machine file, the ledger lines. No I/O: every input is a
//! value, so every rule is tested without a machine.
//!
//! The rule (the only one): a job of `want` MB starts only if
//!     memory left >= what every running job and every reserved process may STILL take + want + floor.
//! Each term is a CEILING the kernel enforces (a job's hard limit, a VM's memory cap, a RAM disk's size),
//! so the sum can never exceed what the machine holds, whatever the jobs do after starting.
//! ⚠️ NEVER replace it by a watcher (a look between two growths proves nothing: a build commits GBs in a
//! second) and NEVER by a measured average (a peak is what freezes a machine with no page file).
#![forbid(unsafe_code)]

pub mod cores;
pub mod plan;

use std::fmt;

/// Something that may still grow: a running job (its declared ceiling) or a reserved process (its cap).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub name: String,
    pub max_mb: u64,
    /// What it already holds (counted in "memory left" already); `None` = unreadable, all of `max_mb` counted.
    pub used_mb: Option<u64>,
}

impl Held {
    /// What it may still take. Unreadable use counts as zero use, so the whole ceiling is reserved:
    /// an unknown is never guessed in the dangerous direction.
    pub fn may_grow_mb(&self) -> u64 {
        self.max_mb.saturating_sub(self.used_mb.unwrap_or(0))
    }
}

/// A refusal, with every number of the addition (said to the human as is).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub left_mb: Option<u64>,
    pub held_mb: u64,
    pub want_mb: u64,
    pub floor_mb: u64,
    /// The three biggest holders, biggest first: who to close to make room.
    pub biggest: Vec<(String, u64)>,
    /// The three biggest programs OUTSIDE the door (every process of the machine, summed by name), biggest first,
    /// read only when refusing. ⚠️ NEVER dropped from the line: 2026-12-13, a build refused with « 0 MB others
    /// may still take » named no one, and the 7 GB that were missing could no longer be measured afterwards.
    pub outside: Vec<(String, u64)>,
}

/// The `n` biggest programs, each name summed over its processes (11 browser processes are one program),
/// biggest first, ties by name; zero-sized ones never named.
pub fn biggest_by_name(processes: Vec<(String, u64)>, n: usize) -> Vec<(String, u64)> {
    let mut sum: Vec<(String, u64)> = Vec::new();
    for (name, mb) in processes {
        match sum.iter_mut().find(|(s, _)| *s == name) {
            Some(e) => e.1 = e.1.saturating_add(mb),
            None => sum.push((name, mb)),
        }
    }
    sum.retain(|(_, mb)| *mb > 0);
    sum.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| x.0.cmp(&y.0)));
    sum.truncate(n);
    sum
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.left_mb {
            None => write!(f, "memory left unreadable on this machine: nothing starts without proof it fits")?,
            Some(l) => write!(
                f,
                "memory left {l} MB < {} MB others may still take + {} MB asked + {} MB floor",
                self.held_mb, self.want_mb, self.floor_mb
            )?,
        }
        if !self.biggest.is_empty() {
            let b: Vec<String> = self.biggest.iter().map(|(n, m)| format!("{n} {m} MB")).collect();
            write!(f, " (may still take: {})", b.join(", "))?;
        }
        if !self.outside.is_empty() {
            let b: Vec<String> = self.outside.iter().map(|(n, m)| format!("{n} {m} MB")).collect();
            write!(f, " (biggest outside the door: {})", b.join(", "))?;
        }
        Ok(())
    }
}

/// The addition. `left_mb` = what the machine can still give (Windows: commit left; Linux: MemAvailable).
pub fn admit(left_mb: Option<u64>, held: &[Held], floor_mb: u64, want_mb: u64) -> Result<(), Refusal> {
    let held_mb: u64 = held.iter().map(Held::may_grow_mb).fold(0, u64::saturating_add);
    let need = held_mb.saturating_add(want_mb).saturating_add(floor_mb);
    match left_mb {
        Some(l) if l >= need => Ok(()),
        _ => {
            let mut b: Vec<(String, u64)> = held.iter().map(|h| (h.name.clone(), h.may_grow_mb())).filter(|(_, m)| *m > 0).collect();
            b.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| x.0.cmp(&y.0)));
            b.truncate(3);
            Err(Refusal { left_mb, held_mb, want_mb, floor_mb, biggest: b, outside: Vec::new() })
        }
    }
}

/// What a refused request does next (2026-12-13, operator: « few memory or a lot, it works the same; only an
/// irreducible minimum »). 🛑 A `wait: true` request is refused ONLY when waiting cannot help: the memory is
/// unreadable, or the job plus the floor is bigger than the whole machine (RAM + swap). Everything else waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Refused now, named (`--no-wait`, memory unreadable, or the job can never fit this machine).
    Refuse,
    /// A job of the door or a more important claim holds the room: the kernel says when it ends.
    WaitForHolders,
    /// Only programs OUTSIDE the door hold the room (a browser, a game, an AI started by hand). ⚠️ Before
    /// 2026-12-13 this was a refusal: the bench VM was refused while the memory came back seconds later.
    WaitForMemory,
}

/// `machine_mb` = RAM + swap (None: unknown, then never "too big", the reading at the door still decides).
pub fn next(wait: bool, holders: usize, claimed: bool, left_mb: Option<u64>, machine_mb: Option<u64>, floor_mb: u64, want_mb: u64) -> Next {
    if !wait || left_mb.is_none() {
        return Next::Refuse;
    }
    if holders > 0 || claimed {
        return Next::WaitForHolders;
    }
    match machine_mb {
        Some(m) if want_mb.saturating_add(floor_mb) > m => Next::Refuse,
        _ => Next::WaitForMemory,
    }
}

/// The ceiling a job asking "between `min_mb` and `max_mb`" gets: all the room up to `max_mb` (room = memory
/// left − what the others may still take − the floor), or `min_mb` when less than that fits (then `admit`
/// refuses it by name). Decided under the machine lock with the same reading as `admit`: a job sized from a
/// reading taken a few ms earlier would be refused at the boundary.
pub fn fit(left_mb: Option<u64>, held: &[Held], floor_mb: u64, min_mb: u64, max_mb: u64) -> u64 {
    let held_mb: u64 = held.iter().map(Held::may_grow_mb).fold(0, u64::saturating_add);
    let room = left_mb.map_or(0, |l| l.saturating_sub(held_mb).saturating_sub(floor_mb));
    if room >= min_mb { room.min(max_mb).max(min_mb) } else { min_mb }
}

/// The machine file: what THIS machine keeps for the human and which processes may grow outside any job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Memory kept for the human's own programs (MB), never given to a job.
    pub floor_mb: u64,
    /// Processes that grow outside admit up to a cap the kernel enforces: (process name, cap MB).
    /// Example: a VM capped by its hypervisor, a RAM disk capped by its size.
    pub reserves: Vec<(String, u64)>,
    /// Ceiling of a LEARNED job's first run (`admit run --learn`, nothing measured yet), MB.
    pub learn_first_mb: u64,
    /// The planner's lines (`plan::POLICY_KEYS`), checked here, applied by `Settings::policy` once the
    /// machine's profile is detected.
    pub policy_lines: Vec<(usize, Vec<String>)>,
    /// Cores kept for the human, never given to a job (`reserve-cores <n>`, default 0, DESIGN.md section 10).
    pub reserve_cores: u32,
}

impl Settings {
    /// The machine's policy: the detected profile (or the file's `profile`), then every key of the file.
    pub fn policy(&self, detected: plan::Profile) -> Result<plan::Policy, String> {
        let l: Vec<(usize, Vec<&str>)> = self.policy_lines.iter().map(|(n, w)| (*n, w.iter().map(String::as_str).collect())).collect();
        plan::parse_policy(&l, detected)
    }

    /// The policy for this machine: `ram_mb` None = the machine could not be read (then the detected profile is
    /// desktop), and a profile WRITTEN in the file still applies. A bad file: None.
    pub fn policy_for(&self, ram_mb: Option<u64>, battery: bool, desktop: bool) -> Option<plan::Policy> {
        let detected = ram_mb.map_or(plan::Profile::Desktop, |r| plan::detect_profile(r, battery, desktop));
        self.policy(detected).ok()
    }
}

/// The floor when the machine file is absent: 3 GB for the human (enough for a desktop and a browser).
pub const DEFAULT_FLOOR_MB: u64 = 3072;

/// A learned job's first ceiling when the machine file says nothing: 2 GB, enough for most renders and
/// builds; a job that needs more hits it once and learns (`learned_after`).
pub const DEFAULT_LEARN_FIRST_MB: u64 = 2048;

impl Default for Settings {
    fn default() -> Self {
        Settings {
            floor_mb: DEFAULT_FLOOR_MB,
            reserves: Vec::new(),
            learn_first_mb: DEFAULT_LEARN_FIRST_MB,
            policy_lines: Vec::new(),
            reserve_cores: 0,
        }
    }
}

/// Parses the machine file. Lines: `floor-mb <MB>` (once), `learn-first-mb <MB>` (once), `reserve-cores <n>` (once),
/// `reserve <process name> <cap MB>` (any number),
/// `#` comments, blank lines. An unknown key, a repeated `floor-mb` or a bad number is a named refusal,
/// never a default (a typo would otherwise silently drop a reserve).
/// The machine file's own keys; with `plan::POLICY_KEYS`, every key the file accepts. ⚠️ ONE list: the parser's
/// refusal names them from here and `docs_tests` holds DESIGN.md and README.md to it.
pub const MACHINE_KEYS: [&str; 4] = ["floor-mb", "learn-first-mb", "reserve", "reserve-cores"];

pub fn parse_settings(text: &str) -> Result<Settings, String> {
    let mut s = Settings::default();
    let mut floor_seen = false;
    let mut learn_seen = false;
    let mut cores_seen = false;
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let w: Vec<&str> = line.split_whitespace().collect();
        let num = |v: &str| v.parse::<u64>().map_err(|_| format!("line {}: « {v} » is not a number of MB", i + 1));
        match w.as_slice() {
            ["floor-mb", v] if !floor_seen => {
                s.floor_mb = num(v)?;
                floor_seen = true;
            }
            ["floor-mb", _] => return Err(format!("line {}: floor-mb given twice", i + 1)),
            ["learn-first-mb", v] if !learn_seen => {
                s.learn_first_mb = num(v)?.max(1);
                learn_seen = true;
            }
            ["learn-first-mb", _] => return Err(format!("line {}: learn-first-mb given twice", i + 1)),
            ["reserve-cores", _] if cores_seen => return Err(format!("line {}: reserve-cores given twice", i + 1)),
            ["reserve-cores", v] => {
                s.reserve_cores = v.parse::<u32>().map_err(|_| format!("line {}: « {v} » is not a number of cores", i + 1))?;
                cores_seen = true;
            }
            ["reserve", name, v] => s.reserves.push(((*name).to_string(), num(v)?)),
            [k, ..] if plan::POLICY_KEYS.contains(k) => s.policy_lines.push((i + 1, w.iter().map(|x| (*x).to_string()).collect())),
            _ => return Err(format!("line {}: unknown or malformed « {line} » (keys: {}, {})", i + 1, MACHINE_KEYS.join(", "), plan::POLICY_KEYS.join(", "))),
        }
    }
    s.policy(plan::Profile::Desktop)?;
    Ok(s)
}

/// How much a job matters and whether stopping it loses only time. The scale is the fleet's, the same on
/// every machine: 0 background work nobody waits for, 1 builds, 2 what the human is waiting for (an answer
/// of the local AI), higher for whatever a machine file of the caller decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rank {
    pub priority: u8,
    /// `true`: its owner restarts it when asked to give way (`Hold::asked_to_yield`), so a more important job
    /// may ask it to stop. `false`: never asked, whatever its priority (a job that would lose its work).
    pub yields: bool,
}

fn clean_name(name: &str) -> String {
    name.replace(['\n', '\r'], " ").trim_start_matches('^').to_string()
}

/// One ledger entry: a running job's declared ceiling, the kernel object holding it (`key`: a Windows job
/// name, `-` when none), its rank and its name. File name = `<pid>-<start>`, the process's identity (a pid
/// alone is reused).
/// ⚠️ The rank is a token AFTER the key (`^<priority><y|n>`): a reader that predates ranks reads it as the
/// start of the name, so it still counts the job whole. NEVER put it before the key.
/// ⚠️ The cores (`~<n>`, DESIGN.md section 10) come AFTER the rank for the same reason: a reader that predates
/// them reads `~4 forge x` as the name; memory, key and rank are read exactly as before. `None` writes nothing
/// (the bytes of a line without cores never changed).
pub fn ledger_line(max_mb: u64, beside_mb: u64, key: &str, rank: Rank, cores: Option<u32>, name: &str) -> String {
    let key = if key.is_empty() { "-".to_string() } else { key.replace(char::is_whitespace, "_") };
    let cores = cores.map(|c| format!("~{c} ")).unwrap_or_default();
    format!("{max_mb}+{beside_mb} {key} ^{}{} {cores}{}\n", rank.priority, if rank.yields { 'y' } else { 'n' }, clean_name(name))
}

/// Splits an optional `~<cores> ` off the front of a name (a ledger line's tail after its rank).
fn cores_and_name(rest: String) -> (Option<u32>, String) {
    if let Some(t) = rest.strip_prefix('~')
        && let Some((c, name)) = t.split_once(' ')
        && let Ok(c) = c.parse::<u32>()
    {
        return (Some(c), name.to_string());
    }
    (None, rest)
}

fn parse_rank(token: &str) -> Option<Rank> {
    let t = token.strip_prefix('^')?;
    let (p, y) = t.split_at(t.len().checked_sub(1)?);
    let yields = match y {
        "y" => true,
        "n" => false,
        _ => return None,
    };
    Some(Rank { priority: p.parse().ok()?, yields })
}

/// Splits `^<rank> <name>`; a rest without a rank (a line from before ranks) is rank 0, never asked to yield.
fn rank_and_name(rest: &str) -> (Rank, String) {
    let (first, name) = rest.split_once(' ').unwrap_or((rest, ""));
    match parse_rank(first) {
        Some(r) => (r, name.to_string()),
        None => (Rank::default(), rest.to_string()),
    }
}

/// A ledger entry read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub max_mb: u64,
    /// Memory the job takes OUTSIDE its process tree (a RAM disk it writes to): counted whole while it runs.
    pub beside_mb: u64,
    /// `None` when the job has no kernel object (no hard ceiling on this OS).
    pub key: Option<String>,
    pub rank: Rank,
    /// Cores the job keeps busy; `None` = undeclared (counted as every usable core, `cores::cores_fit`).
    pub cores: Option<u32>,
    pub name: String,
}

/// Reads a ledger entry back; `None` = torn or foreign (then the reader drops it).
pub fn parse_ledger_line(text: &str) -> Option<Entry> {
    let mut w = text.trim_end().splitn(3, ' ');
    let (max, beside) = w.next()?.split_once('+')?;
    let (max_mb, beside_mb) = (max.parse().ok()?, beside.parse().ok()?);
    let key = w.next()?;
    let (rank, rest) = rank_and_name(w.next()?);
    let (cores, name) = cores_and_name(rest);
    Some(Entry { max_mb, beside_mb, key: (key != "-").then(|| key.to_string()), rank, cores, name })
}

/// `<pid>-<start>` of a ledger file name.
pub fn parse_ledger_name(file: &str) -> Option<(u32, u64)> {
    let (p, s) = file.split_once('-')?;
    Some((p.parse().ok()?, s.parse().ok()?))
}

/// A request WAITING for room, written beside the ledger (`<pid>-<start>.<n>.want`) while it waits: a less
/// important request counts it as held, so a job that gave way, or any newcomer of lower priority, never
/// takes the room freed for it. Same rank token as a ledger line.
pub fn claim_line(want_mb: u64, priority: u8, name: &str) -> String {
    format!("{want_mb} ^{priority}n {}\n", clean_name(name))
}

/// A claim read back: (MB wanted, priority, name); `None` = torn.
pub fn parse_claim_line(text: &str) -> Option<(u64, u8, String)> {
    let (want, rest) = text.trim_end().split_once(' ')?;
    let (first, name) = rest.split_once(' ').unwrap_or((rest, ""));
    Some((want.parse().ok()?, parse_rank(first)?.priority, name.to_string()))
}

/// `<pid>-<start>` of a claim file name (`<pid>-<start>.<n>.want`).
pub fn parse_claim_name(file: &str) -> Option<(u32, u64)> {
    let stem = file.strip_suffix(".want")?;
    let (id, _n) = stem.split_once('.')?;
    parse_ledger_name(id)
}

/// The claims a request of `priority` must count: only those of a STRICTLY higher priority (equals queue on
/// the kernel's wake-ups, as before ranks existed). Each is held whole: nothing of it is used yet.
pub fn claims_above(priority: u8, claims: &[(u64, u8, String)]) -> Vec<Held> {
    claims.iter().filter(|(_, p, _)| *p > priority).map(|(w, p, n)| Held { name: format!("{n} (waiting, priority {p})"), max_mb: *w, used_mb: Some(0) }).collect()
}

/// A running job that may be asked to give way: its index in the `held` list given to `yield_plan`, its rank
/// and its start (a larger start = younger = less work lost).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub held: usize,
    pub rank: Rank,
    pub born: u64,
}

/// Which running jobs to ask to give way so a job of `want_mb` at `priority` fits, or `None` when even all of
/// them would not make room (then nobody is stopped for nothing). Only jobs that YIELD and matter LESS are
/// asked; the least important first, then the youngest (it lost the least work), and no more than needed.
/// Stopping one frees its whole entry: what it uses comes back to `left`, what it may still take leaves the sum.
pub fn yield_plan(left_mb: Option<u64>, held: &[Held], floor_mb: u64, want_mb: u64, priority: u8, candidates: &[Candidate]) -> Option<Vec<usize>> {
    let mut left = left_mb?;
    let mut order: Vec<&Candidate> = candidates.iter().filter(|c| c.rank.yields && c.rank.priority < priority && c.held < held.len()).collect();
    order.sort_by(|a, b| a.rank.priority.cmp(&b.rank.priority).then(b.born.cmp(&a.born)).then(a.held.cmp(&b.held)));
    let mut gone = vec![false; held.len()];
    let mut chosen = Vec::new();
    for c in order {
        gone[c.held] = true;
        left = left.saturating_add(held[c.held].used_mb.unwrap_or(0));
        chosen.push(c.held);
        let rest: Vec<Held> = held.iter().zip(&gone).filter(|(_, g)| !**g).map(|(h, _)| h.clone()).collect();
        if admit(Some(left), &rest, floor_mb, want_mb).is_ok() {
            return Some(chosen);
        }
    }
    None
}

/// `<distro>/<unit>` of a job whose memory lives in a systemd unit of a WSL distribution (Windows): its
/// processes are not Windows processes, so their memory sits in the WSL VM's pool (`vmmemWSL`), already out of
/// « memory left », while the job seen from Windows (`wsl.exe`) holds a few MB. Without this, the door counts
/// that memory twice (once used in the pool, once « may still take » for the job).
/// 🛑 Both names are read back from the shared ledger and passed to `wsl.exe` as ONE argument each (never a
/// shell): only `[A-Za-z0-9._-]`, never empty, never `.`/`..`; anything else = `None` (refused by `run`,
/// counted whole by a reader). NEVER widen this set: the ledger folder is writable by every user.
pub fn parse_wsl_unit(s: &str) -> Option<(&str, &str)> {
    let (distro, unit) = s.trim_end().split_once('/')?;
    let ok = |n: &str| !n.is_empty() && n != "." && n != ".." && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    (ok(distro) && ok(unit)).then_some((distro, unit))
}

/// The ceiling a LEARNED job asks (`admit run --learn`): half again its biggest measured peak (a job's peak
/// moves from run to run: a render of a longer clip, a build of one more crate), else the machine's first
/// size; never above the caller's cap. 🛑 Never a number written by a human: a written size is wrong the day
/// the job changes; the kernel's peak is not.
pub fn learned_ceiling(known_mb: Option<u64>, first_mb: u64, cap_mb: Option<u64>) -> u64 {
    let want = known_mb.map_or(first_mb, |k| k.saturating_add(k / 2)).max(1);
    cap_mb.map_or(want, |c| want.min(c.max(1)))
}

/// What a learned job's run teaches (the stored peak, MB). Killed or refused AT its ceiling: it needed at
/// least what it was given, so the next ceiling grows by half (`learned_ceiling`). Otherwise its measured peak.
/// 🛑 NEVER lowered: one small run must not shrink the room the big one needs (the same rule as forge's
/// `measured_need`); under-asking is caught by the kernel ceiling, over-asking only waits longer.
pub fn learned_after(known_mb: Option<u64>, peak_mb: Option<u64>, hit: bool, given_mb: u64) -> Option<u64> {
    let seen = if hit { Some(given_mb) } else { peak_mb };
    match (known_mb, seen) {
        (Some(k), Some(s)) => Some(k.max(s)),
        (k, s) => k.or(s),
    }
}

/// A learned job's name, the key of its stored peak (one file in the shared folder): letters, digits, `._-`,
/// 1 to 100 characters. Anything else is refused by name, never cleaned up into another job's key.
pub fn learned_name_ok(name: &str) -> bool {
    (1..=100).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// A job started through `wsl` / `wsl.exe` WITHOUT naming the unit its memory lives in: REFUSED by `run`.
/// 🛑 Its work runs in the WSL VM, out of sight of the Windows job object: unnamed, the door can only count its
/// whole ceiling as « may still take » while the same pages also sit in the WSL pool (counted twice, 08/12/2026:
/// a build beside the bench VM refused for memory nobody held). Fail-closed by construction: no caller can
/// forget it. `--wsl-unit <distro>/<unit>` names it (`systemd-run --scope --unit=<unit>` in the distribution).
pub fn wsl_job_unnamed(program: &str, wsl_unit: Option<&str>) -> bool {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program).to_ascii_lowercase();
    (name == "wsl" || name == "wsl.exe") && wsl_unit.is_none()
}

/// The unit's cgroup file read in the distribution (cgroup v2, systemd's system slice). A name ending in
/// `.scope` or `.service` is taken as is, any other gets `.service`. ⚠️ A program `wsl.exe` starts from Windows
/// lives OUTSIDE every unit (cgroup `/non-systemd`, measured 08/12/2026: QEMU 1.3 GB there, its service 2 MB):
/// the caller runs it in a scope (`systemd-run --scope --unit=<name>`) and names `<name>.scope`.
pub fn wsl_unit_cgroup_file(unit: &str) -> String {
    let unit = if unit.ends_with(".scope") || unit.ends_with(".service") { unit.to_string() } else { format!("{unit}.service") };
    format!("/sys/fs/cgroup/system.slice/{unit}/memory.current")
}

/// `memory.current` (bytes) to MB, rounded UP (the safe direction: more used = less « may still take » is
/// wrong only if rounded down). Anything but one integer = `None` (the job is then counted whole).
pub fn cgroup_bytes_to_mb(text: &str) -> Option<u64> {
    let b: u64 = text.trim().parse().ok()?;
    Some(b.div_ceil(1024 * 1024))
}

/// The reads one decision makes: ONE per distribution, whatever the number of jobs, each listing its units once
/// (first-seen order). 🛑 NEVER one read per job: each read is a `wsl.exe` start (~0.2 s) under the MACHINE lock,
/// so N jobs would hold every door N times longer (the cost must grow with the distributions, never the jobs).
pub fn wsl_reads<'a>(units: &[(&'a str, &'a str)]) -> Vec<(&'a str, Vec<&'a str>)> {
    let mut out: Vec<(&str, Vec<&str>)> = Vec::new();
    for &(distro, unit) in units {
        match out.iter_mut().find(|(d, _)| *d == distro) {
            Some((_, us)) if !us.contains(&unit) => us.push(unit),
            Some(_) => {}
            None => out.push((distro, vec![unit])),
        }
    }
    out
}

/// `head -v -n 1 <file>...` output to (file, MB): each file's block is `==> <file> <==` then its first line. A file
/// that could not be read prints no block (its unit is then absent = counted whole); a value that is no integer is
/// skipped the same way. Never positional: a missing file can never shift a value onto another unit.
pub fn parse_head_blocks(text: &str) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut file: Option<&str> = None;
    for line in text.lines() {
        if let Some(f) = line.strip_prefix("==> ").and_then(|l| l.strip_suffix(" <==")) {
            file = Some(f);
        } else if let Some(f) = file.take() {
            if let Some(mb) = cgroup_bytes_to_mb(line) {
                out.push((f.to_string(), mb));
            }
        }
    }
    out
}

/// A line of the WAIT REPORT (`ADMIT_WAIT_REPORT`): `wait <id> <unix ms>` when a request starts waiting for room,
/// `done <id> <unix ms>` when it stops (admitted or refused). Append-only, two lines per waiting request. A caller
/// that times its child (a bench step) takes these waits off its time limit: waiting for room is not the work.
/// ⚠️ FROZEN format: other tools read it (assay), never reformed.
pub fn wait_line(done: bool, id: &str, unix_ms: u64) -> String {
    format!("{} {id} {unix_ms}\n", if done { "done" } else { "wait" })
}

/// Milliseconds the requests of a wait report waited, as of `now_ms`: closed waits whole, open ones up to now.
/// A malformed line is ignored (a torn append is the last line, a wait then counts from its start or not at all).
pub fn waited_ms(report: &str, now_ms: u64) -> u64 {
    let mut open: Vec<(&str, u64)> = Vec::new();
    let mut total = 0u64;
    for l in report.lines() {
        let mut w = l.split(' ');
        let (Some(kind), Some(id), Some(ms), None) = (w.next(), w.next(), w.next().and_then(|m| m.parse::<u64>().ok()), w.next()) else { continue };
        match kind {
            "wait" => open.push((id, ms)),
            "done" => {
                if let Some(i) = open.iter().position(|(o, _)| *o == id) {
                    total = total.saturating_add(ms.saturating_sub(open.swap_remove(i).1));
                }
            }
            _ => {}
        }
    }
    open.iter().fold(total, |t, (_, s)| t.saturating_add(now_ms.saturating_sub(*s)))
}

#[cfg(test)]
mod wait_report_tests {
    use super::*;

    /// 2026-12-13: a bench step was cut at its 60 s limit while its build only waited at the door.
    #[test]
    fn a_wait_report_counts_closed_and_open_waits_only() {
        let r = [wait_line(false, "7-1", 1000), wait_line(false, "8-2", 1500), wait_line(true, "7-1", 4000)].concat();
        assert_eq!(r, "wait 7-1 1000\nwait 8-2 1500\ndone 7-1 4000\n");
        assert_eq!(waited_ms(&r, 5000), 3000 + 3500, "one closed, one open up to now");
        assert_eq!(waited_ms(&format!("{r}done 8-2 2500\n"), 9000), 3000 + 1000, "both closed: now no longer counts");
        assert_eq!(waited_ms("done 9-9 100\nwait x\nnoise 1 2\nwait 1-1 10 extra\n", 50), 0, "unmatched and malformed lines count nothing");
        assert_eq!(waited_ms("wait 1-1 100\n", 50), 0, "a clock that went back never underflows");
    }

    /// A `done` closes ITS wait only: another request's end leaves an open wait counting up to now.
    #[test]
    fn a_done_line_closes_only_the_wait_of_its_own_request() {
        assert_eq!(waited_ms("wait a 1000\ndone b 5000\n", 6000), 5000);
    }
}

#[cfg(test)]
mod outside_tests {
    use super::*;

    /// 2026-12-13: the bench VM was refused because a browser held the room for a few seconds. Waiting is the
    /// answer whenever waiting can help; refused only for `--no-wait`, an unreadable machine, or a job bigger
    /// than the machine itself (the irreducible minimum).
    #[test]
    fn a_waiting_request_is_refused_only_when_waiting_cannot_help() {
        let n = |wait, holders, claimed, left, machine, want| next(wait, holders, claimed, left, machine, 3072, want);
        assert_eq!(n(false, 1, true, Some(1), Some(32768), 2600), Next::Refuse, "--no-wait never waits");
        assert_eq!(n(true, 0, false, None, Some(32768), 2600), Next::Refuse, "memory unreadable: refused, never a blind wait");
        assert_eq!(n(true, 1, false, Some(1), Some(32768), 2600), Next::WaitForHolders);
        assert_eq!(n(true, 0, true, Some(1), Some(32768), 2600), Next::WaitForHolders, "a claim is waited for like a job");
        assert_eq!(n(true, 0, false, Some(1), Some(32768), 2600), Next::WaitForMemory, "held outside the door: waited for");
        assert_eq!(n(true, 0, false, Some(1), None, 2600), Next::WaitForMemory, "machine size unknown: never called too big");
        assert_eq!(n(true, 0, false, Some(1), Some(5672), 2600), Next::WaitForMemory, "exactly the machine: still fits");
        assert_eq!(n(true, 0, false, Some(1), Some(5671), 2600), Next::Refuse, "bigger than the machine: never fits");
        assert_eq!(n(true, 0, false, Some(1), Some(1), u64::MAX), Next::Refuse, "never wraps");
    }

    #[test]
    fn a_refusal_names_the_biggest_programs_outside_the_door() {
        let p = |n: &str, m: u64| (n.to_string(), m);
        let seen = vec![p("firefox", 300), p("vmmemWSL", 1052), p("firefox", 2006), p("RamDyn", 4277), p("idle", 0), p("claude", 710), p("dwm", 197)];
        let top = biggest_by_name(seen, 3);
        assert_eq!(top, vec![p("RamDyn", 4277), p("firefox", 2306), p("vmmemWSL", 1052)]);
        assert_eq!(biggest_by_name(vec![p("b", 5), p("a", 5), p("z", 0)], 3), vec![p("a", 5), p("b", 5)]);
        let mut r = admit(Some(4343), &[], 3072, 1904).unwrap_err();
        assert!(!r.to_string().contains("outside"), "{r}");
        r.outside = top;
        let l = r.to_string();
        assert!(l.ends_with(" (biggest outside the door: RamDyn 4277 MB, firefox 2306 MB, vmmemWSL 1052 MB)"), "{l}");
    }
}

#[cfg(test)]
mod wsl_unit_tests {
    use super::*;

    #[test]
    fn one_read_per_distribution_whatever_the_number_of_jobs() {
        let mut units = Vec::new();
        for i in 0..10 {
            units.push((if i % 2 == 0 { "arch" } else { "ubuntu" }, ["a", "b", "c", "d", "e"][i / 2]));
        }
        units.push(("arch", "a"));
        let reads = wsl_reads(&units);
        assert_eq!(reads.len(), 2, "10 jobs on 2 distributions must cost 2 reads: {reads:?}");
        assert_eq!(reads[0], ("arch", vec!["a", "b", "c", "d", "e"]));
        assert_eq!(reads[1].1.len(), 5);
        assert!(wsl_reads(&[]).is_empty());
    }

    #[test]
    fn head_blocks_never_shift_a_value() {
        let t = "==> /f/a <==\n2097152\n\n==> /f/c <==\n1048577\n";
        assert_eq!(parse_head_blocks(t), vec![("/f/a".to_string(), 2), ("/f/c".to_string(), 2)]);
        assert_eq!(parse_head_blocks("==> /f/a <==\nmax\n==> /f/b <==\n0\n"), vec![("/f/b".to_string(), 0)]);
        assert!(parse_head_blocks("2097152\n").is_empty(), "a value without its file is never taken");
    }

    #[test]
    fn a_learned_job_asks_what_it_measured_never_a_written_number() {
        assert_eq!(learned_ceiling(None, 2048, None), 2048, "first run: the machine's first size");
        assert_eq!(learned_ceiling(None, 2048, Some(1000)), 1000, "never above the cap");
        assert_eq!(learned_ceiling(Some(1000), 2048, None), 1500, "half again its peak");
        assert_eq!(learned_ceiling(Some(1000), 2048, Some(1200)), 1200);
        assert_eq!(learned_ceiling(Some(0), 0, None), 1, "never a zero ceiling");
        assert_eq!(learned_after(None, Some(300), false, 2048), Some(300), "the first peak is the measure");
        assert_eq!(learned_after(Some(900), Some(300), false, 1350), Some(900), "never lowered");
        assert_eq!(learned_after(Some(300), Some(700), false, 450), Some(700), "a bigger run raises it");
        assert_eq!(learned_after(Some(300), Some(10), true, 450), Some(450), "hit: at least what it was given");
        assert_eq!(learned_after(None, None, false, 2048), None, "nothing measured, nothing learned");
        assert_eq!(learned_after(Some(5), None, false, 8), Some(5));
        assert!(learned_name_ok("pub3d-render.v2") && !learned_name_ok("a b") && !learned_name_ok("") && !learned_name_ok("../x"));
        assert!(!learned_name_ok(&"a".repeat(101)));
        let s = parse_settings("learn-first-mb 512\n").unwrap();
        assert_eq!((s.learn_first_mb, s.floor_mb), (512, DEFAULT_FLOOR_MB));
        assert_eq!(parse_settings("").unwrap().learn_first_mb, DEFAULT_LEARN_FIRST_MB);
        assert!(parse_settings("learn-first-mb 1\nlearn-first-mb 2").unwrap_err().contains("twice"));
        // reserve-cores: read once, a number of cores, default 0.
        assert_eq!(parse_settings("reserve-cores 2\nfloor-mb 10\n").unwrap().reserve_cores, 2);
        assert_eq!(parse_settings("").unwrap().reserve_cores, 0);
        assert!(parse_settings("reserve-cores 1\nreserve-cores 2").unwrap_err().contains("twice"));
        assert!(parse_settings("reserve-cores two").unwrap_err().contains("number of cores"));
    }

    #[test]
    fn a_wsl_job_must_name_where_its_memory_lives() {
        assert!(wsl_job_unnamed("wsl.exe", None));
        assert!(wsl_job_unnamed("WSL", None));
        assert!(wsl_job_unnamed("bin\\wsl.exe", None));
        assert!(!wsl_job_unnamed("wsl.exe", Some("archlinux/forge-1.scope")));
        assert!(!wsl_job_unnamed("cargo", None));
        assert!(!wsl_job_unnamed("wslview", None), "only wsl itself runs a job in the VM");
    }

    #[test]
    fn a_wsl_unit_names_only_plain_names() {
        assert_eq!(parse_wsl_unit("archlinux/arch-apercu\n"), Some(("archlinux", "arch-apercu")));
        assert_eq!(parse_wsl_unit("Ubuntu-24.04/qemu_vm.1"), Some(("Ubuntu-24.04", "qemu_vm.1")));
        for bad in ["archlinux", "/u", "d/", "d/u/v", "d/u v", "d/../x", "d/..", "./u", "d/u;rm", "d/$(x)", "d/u\\x", "d\"/u"] {
            assert_eq!(parse_wsl_unit(bad), None, "{bad}");
        }
    }

    #[test]
    fn cgroup_memory_is_rounded_up() {
        assert_eq!(cgroup_bytes_to_mb("2371584\n"), Some(3));
        assert_eq!(cgroup_bytes_to_mb("1048576"), Some(1));
        assert_eq!(cgroup_bytes_to_mb("0"), Some(0));
        assert_eq!(cgroup_bytes_to_mb("max"), None);
        assert_eq!(cgroup_bytes_to_mb(""), None);
        assert_eq!(wsl_unit_cgroup_file("arch-apercu"), "/sys/fs/cgroup/system.slice/arch-apercu.service/memory.current");
        assert_eq!(wsl_unit_cgroup_file("vm.service"), "/sys/fs/cgroup/system.slice/vm.service/memory.current");
        assert_eq!(wsl_unit_cgroup_file("arch-apercu-vm.scope"), "/sys/fs/cgroup/system.slice/arch-apercu-vm.scope/memory.current");
    }
}

#[cfg(test)]
mod fit_tests {
    use super::*;

    #[test]
    fn fit_takes_the_room_between_min_and_max() {
        let h = [Held { name: "a".into(), max_mb: 3_000, used_mb: Some(1_000) }];
        // left 10 000 − 2 000 may grow − 3 072 floor = 4 928 of room.
        assert_eq!(fit(Some(10_000), &h, 3_072, 1_024, 8_000), 4_928);
        assert_eq!(fit(Some(10_000), &h, 3_072, 1_024, 2_000), 2_000);
        assert_eq!(fit(Some(10_000), &h, 3_072, 4_928, 9_000), 4_928);
        // Less than the minimum fits: the minimum is asked, and admit refuses it.
        assert_eq!(fit(Some(10_000), &h, 3_072, 4_929, 9_000), 4_929);
        assert!(admit(Some(10_000), &h, 3_072, fit(Some(10_000), &h, 3_072, 4_929, 9_000)).is_err());
        assert_eq!(fit(None, &h, 3_072, 1_024, 8_000), 1_024);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(name: &str, max: u64, used: Option<u64>) -> Held {
        Held { name: name.into(), max_mb: max, used_mb: used }
    }

    #[test]
    fn admitted_only_when_every_ceiling_fits() {
        let held = [h("vm", 10_000, Some(4_000)), h("build", 2_000, Some(500))];
        // 6 000 + 1 500 may still grow, + 1 000 asked + 3 000 floor = 11 500.
        assert!(admit(Some(11_500), &held, 3_000, 1_000).is_ok());
        let r = admit(Some(11_499), &held, 3_000, 1_000).unwrap_err();
        assert_eq!(r.held_mb, 7_500);
        assert_eq!(r.biggest, vec![("vm".into(), 6_000), ("build".into(), 1_500)]);
    }

    #[test]
    fn unknown_use_reserves_the_whole_ceiling() {
        assert_eq!(h("ramdisk", 12_288, None).may_grow_mb(), 12_288);
        assert_eq!(h("over", 100, Some(150)).may_grow_mb(), 0);
    }

    #[test]
    fn unreadable_memory_is_a_refusal() {
        let r = admit(None, &[], 0, 1).unwrap_err();
        assert!(r.to_string().contains("unreadable"));
    }

    #[test]
    fn sums_never_wrap() {
        let held = [h("a", u64::MAX, Some(0)), h("b", u64::MAX, Some(0))];
        assert!(admit(Some(u64::MAX - 1), &held, 0, 0).is_err());
    }

    #[test]
    fn machine_file_is_strict() {
        let s = parse_settings("# pc\nfloor-mb 4096\nreserve vmmemWSL 10240\nreserve RamDyn.exe 12288\n").unwrap();
        assert_eq!(s.floor_mb, 4096);
        assert_eq!(s.reserves, vec![("vmmemWSL".into(), 10_240), ("RamDyn.exe".into(), 12_288)]);
        assert_eq!(parse_settings("").unwrap(), Settings::default());
        assert!(parse_settings("floor-mb 1\nfloor-mb 2").unwrap_err().contains("twice"));
        assert!(parse_settings("reserve vm ten").unwrap_err().contains("not a number"));
        assert!(parse_settings("reserv vm 10").unwrap_err().contains("unknown"));
    }

    #[test]
    fn a_job_that_matters_more_asks_the_least_important_youngest_yielding_jobs_only() {
        let r = |priority, yields| Rank { priority, yields };
        // left 8 000; held: an old build 3 000 (used 1 000), a young build 3 000 (used 500), a render 2 000
        // (used 0, never yields), the floor 1 000.
        let held = [h("old build", 3_000, Some(1_000)), h("young build", 3_000, Some(500)), h("render", 2_000, Some(0))];
        let c = [
            Candidate { held: 0, rank: r(1, true), born: 10 },
            Candidate { held: 1, rank: r(1, true), born: 20 },
            Candidate { held: 2, rank: r(0, false), born: 5 },
        ];
        // An AI answer (priority 2) of 2 000: stopping the young build alone frees 500 + 2 500: enough.
        assert!(admit(Some(8_000), &held, 1_000, 2_000).is_err());
        assert_eq!(yield_plan(Some(8_000), &held, 1_000, 2_000, 2, &c), Some(vec![1]));
        // 4 500: both builds, the young one first.
        assert_eq!(yield_plan(Some(8_000), &held, 1_000, 4_500, 2, &c), Some(vec![1, 0]));
        // More than stopping every yielding job frees: nobody is stopped for nothing.
        assert_eq!(yield_plan(Some(8_000), &held, 1_000, 9_000, 2, &c), None);
        // An equal priority asks nobody (equals wait their turn); nor does an unreadable machine.
        assert_eq!(yield_plan(Some(8_000), &held, 1_000, 2_000, 1, &c), None);
        assert_eq!(yield_plan(None, &held, 1_000, 2_000, 2, &c), None);
        // The least important goes first, whatever its age.
        let c2 = [Candidate { held: 0, rank: r(0, true), born: 1 }, Candidate { held: 1, rank: r(1, true), born: 99 }];
        assert_eq!(yield_plan(Some(8_000), &held, 1_000, 2_000, 2, &c2), Some(vec![0]));
    }

    #[test]
    fn a_waiting_claim_holds_its_room_against_less_important_requests_only() {
        let claims = [(5_000, 2, "ai answer".to_string()), (800, 1, "build".to_string())];
        let for_build = claims_above(1, &claims);
        assert_eq!(for_build, vec![h("ai answer (waiting, priority 2)", 5_000, Some(0))]);
        assert_eq!(claims_above(0, &claims).len(), 2);
        assert!(claims_above(2, &claims).is_empty());
        let line = claim_line(5_000, 2, "^ai\nanswer");
        assert_eq!(parse_claim_line(&line), Some((5_000, 2, "ai answer".into())));
        assert_eq!(parse_claim_line("5000 x"), None);
        assert_eq!(parse_claim_name("12-34.7.want"), Some((12, 34)));
        assert_eq!(parse_claim_name("12-34"), None);
        assert_eq!(parse_ledger_name("12-34.7.want"), None, "a claim is never read as a running job");
    }

    #[test]
    fn ledger_round_trip() {
        let rank = Rank { priority: 2, yields: true };
        let e = parse_ledger_line(&ledger_line(2048, 300, "Global\\admit job", rank, Some(6), "^coquille\nbuild")).unwrap();
        assert_eq!(e, Entry { max_mb: 2048, beside_mb: 300, key: Some("Global\\admit_job".into()), rank, cores: Some(6), name: "coquille build".into() });
        assert_eq!(parse_ledger_line(&ledger_line(1, 0, "", Rank::default(), None, "x")).unwrap().key, None);
        assert_eq!(parse_ledger_line(&ledger_line(1, 0, "", rank, None, "")).unwrap().name, "");
        assert_eq!(parse_ledger_line(&ledger_line(1, 0, "", rank, None, "x")).unwrap().cores, None, "undeclared stays undeclared");
        // A line from before ranks: counted whole, rank 0, never asked to yield.
        let old = parse_ledger_line("12+0 - forge coquille").unwrap();
        assert_eq!((old.max_mb, old.rank, old.name.as_str()), (12, Rank::default(), "forge coquille"));
        // A line without its beside part (torn, or written by a foreign format) is dropped, never half-read.
        assert_eq!(parse_ledger_line("12 - x"), None);
        assert_eq!(parse_ledger_line("x y z"), None);
        assert_eq!(parse_ledger_line("12 key"), None);
        assert_eq!(parse_ledger_name("1234-998877"), Some((1234, 998_877)));
        assert_eq!(parse_ledger_name("1234"), None);
    }
}

#[cfg(test)]
mod docs_tests {
    //! ⚠️ DO NOT REMOVE: the published docs and the parser are two writings of ONE key list. A key added to the
    //! parser and not to DESIGN.md's key table or README.md's list (or one left there after its removal) is red
    //! here, never a silent drift (README missed `yield-grace` until this test, 2026-12-09).
    use super::*;

    fn design_keys() -> Vec<String> {
        let design = include_str!("../../../DESIGN.md");
        let table = design.split("| Key | Values | Role |").nth(1).expect("DESIGN.md has its key table");
        table.lines().skip(2).take_while(|l| l.starts_with('|')).flat_map(|l| {
            let cell = l.split('|').nth(1).unwrap_or("");
            cell.split('`').skip(1).step_by(2).map(|k| k.split_whitespace().next().unwrap_or("").to_string()).collect::<Vec<_>>()
        }).collect()
    }

    #[test]
    fn design_and_readme_name_every_key_and_no_other() {
        let all: Vec<&str> = MACHINE_KEYS.iter().chain(plan::POLICY_KEYS.iter()).copied().collect();
        let design = design_keys();
        for k in &all {
            assert!(design.iter().any(|d| d == k), "DESIGN.md's key table lacks `{k}`");
        }
        for d in &design {
            assert!(all.contains(&d.as_str()), "DESIGN.md's key table names `{d}`, which the parser refuses");
        }
        let readme = include_str!("../../../README.md");
        for k in plan::POLICY_KEYS {
            assert!(readme.contains(&format!("`{k}`")), "README.md lacks policy key `{k}`");
        }
    }

    /// ⚠️ FROZEN BYTES: the ledger and claim files are read by EVERY admit on the machine at once, older pinned
    /// revisions included (forge pins one). Changing these bytes breaks them in silence: add a field the old
    /// parser ignores (expand), never reshape one. Red here = the format moved.
    #[test]
    fn ledger_and_claim_bytes_are_frozen_for_older_readers() {
        let rank = Rank { priority: 1, yields: true };
        assert_eq!(ledger_line(2048, 300, r"Local\admit-7", rank, None, "forge coquille"), "2048+300 Local\\admit-7 ^1y forge coquille\n");
        assert_eq!(ledger_line(5, 0, "", Rank::default(), None, "vm"), "5+0 - ^0n vm\n");
        // Cores: a token after the rank, so the memory, key and rank of an older reader are read as before.
        let with = ledger_line(2048, 300, r"Local\admit-7", rank, Some(6), "forge coquille");
        assert_eq!(with, "2048+300 Local\\admit-7 ^1y ~6 forge coquille\n");
        let older = |t: &str| {
            let mut w = t.trim_end().splitn(3, ' ');
            let (m, b) = w.next().unwrap().split_once('+').unwrap();
            (m.parse::<u64>().unwrap(), b.parse::<u64>().unwrap(), w.next().unwrap().to_string(), rank_and_name(w.next().unwrap()).0)
        };
        assert_eq!(older(&with), (2048, 300, r"Local\admit-7".to_string(), rank), "an older reader counts the same memory");
        let e = parse_ledger_line(&with).unwrap();
        assert_eq!((e.cores, e.name.as_str()), (Some(6), "forge coquille"));
        let e = parse_ledger_line("5+0 - ^0n ~x vm\n").unwrap();
        assert_eq!((e.cores, e.name.as_str()), (None, "~x vm"), "a name that only looks like cores stays a name");
        assert_eq!(claim_line(900, 2, "ai"), "900 ^2n ai\n");
    }
}

#[cfg(test)]
mod policy_for_tests {
    use super::*;

    #[test]
    fn a_written_profile_applies_even_when_the_machine_cannot_be_read() {
        let s = parse_settings("profile small\n").unwrap();
        assert!(s.policy_for(None, false, true).is_some_and(|p| p.one_heavy_at_a_time), "macOS had no reader: `profile small` was ignored");
        assert!(s.policy_for(Some(32768), false, true).is_some_and(|p| p.one_heavy_at_a_time));
        let none = parse_settings("").unwrap();
        assert!(none.policy_for(None, false, true).is_some_and(|p| !p.one_heavy_at_a_time));
    }
}
