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
    /// Set when a waiting request reached `wait-limit-s` and gave up (the Trinity, rule 3): said FIRST on the line.
    pub gave_up_after_s: Option<u64>,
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
        if let Some(s) = self.gave_up_after_s {
            write!(f, "{GAVE_UP}{s} s of waiting (wait-limit-s: never an endless wait): ")?;
        }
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
            Err(Refusal { left_mb, held_mb, want_mb, floor_mb, biggest: b, outside: Vec::new(), gave_up_after_s: None })
        }
    }
}

/// The door's answer to one request. 🛑 A LEASE is admitted whatever the room: its memory is ALREADY taken (a disk
/// image in a RAM disk), so waiting frees nothing, and until it is registered the door counts none of it.
/// 2026-12-20: a 5.5 GB disk lease declared right after a 10 GB install waited, silent, for room above the floor
/// (`admit` with 0 MB asked still demands the floor); its owner gave up and the disk stayed uncounted.
pub fn admit_request(left_mb: Option<u64>, held: &[Held], floor_mb: u64, want_mb: u64, lease: bool) -> Result<(), Refusal> {
    if lease {
        return Ok(());
    }
    admit(left_mb, held, floor_mb, want_mb)
}

/// Whether `admit jobs` lists a registered entry. 🛑 A LEASE is never listed: it is memory declared, no work
/// running. 2026-12-20: the agent's end-of-turn reminder told it to stop the idle build dirs' lease as « heavy
/// work », and the OS updates (`admit jobs` = postpone) would wait forever behind a lease that never ends.
pub fn listed_as_work(priority: u8, below: u8, lease: bool) -> bool {
    priority < below && !lease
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
    /// How long a job must stay quiet to count as IDLE (`idle-window-s`, default 60, DESIGN.md section 12).
    pub idle_window_s: u64,
    /// Below this share of ONE core over the window, a job is idle (`idle-busy-pct`, default 2).
    pub idle_busy_pct: u64,
    /// A waiting request says what it waits for and who holds the room every this many seconds
    /// (`wait-report-s`, default 60; 0 = never). Never a silent wait (2026-12-17: 25 minutes without a word).
    pub wait_report_s: u64,
    /// THE TRINITY, rule 3 (2026-12-20): a request never waits longer than this (`wait-limit-s`, default 600, never 0).
    /// Past it the WAITER gives up, named, and keeps nothing (its claim goes): whoever holds the room keeps it. Paid:
    /// 18 min (12-07), 45 min and 3 h (12-19) of waits nobody ended. ⚠️ Only the code holds the default: older pinned
    /// readers refuse an unknown key, so the machine file names it only once every reader knows it.
    pub wait_limit_s: u64,
    /// Always yes (2026-12-20, operator: « nothing holds memory forever, by design »): `idle-stop no` is REFUSED;
    /// and NO job is ever spared by name (operator, 2026-12-20: « no exception, ever »). Kept as a field for the older
    /// readers' key.
    pub idle_stop: bool,
    /// NOTHING HOLDS THE ROOM FOREVER (2026-12-20): a job held longer than this (`hold-limit-s`, default 3600, never 0)
    /// may be stopped by ANY waiting request, busy or not, whatever its rank or its own consent.
    pub hold_limit_s: u64,
    /// `backfill no`: a request waiting for memory held outside the door keeps holding back smaller ones (strict
    /// order, the biggest never overtaken). Default yes.
    pub backfill: bool,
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

/// The largest floor when the machine file is absent: 3 GB for the human (enough for a desktop and a browser).
pub const DEFAULT_FLOOR_MB: u64 = 3072;

/// The floor when the machine file is absent, SIZED ON THE MACHINE: an eighth of its RAM, at most
/// `DEFAULT_FLOOR_MB`; RAM unreadable = `DEFAULT_FLOOR_MB`.
/// ⚠️ NEVER a fixed floor alone: on a 2 GB machine 3072 MB is more than all its RAM, and the door refused every
/// job, even 64 MB, forever (a fresh Linux install on a 2 GB trial machine, measured). A machine with 24 GB or
/// more keeps exactly the old 3072.
pub fn default_floor_mb(ram_mb: Option<u64>) -> u64 {
    ram_mb.filter(|r| *r > 0).map_or(DEFAULT_FLOOR_MB, |r| (r / 8).min(DEFAULT_FLOOR_MB))
}

/// A job quiet for this long is idle (DESIGN.md section 12): long enough that a build between two crates or a VM
/// between two tests is not taken for asleep, short enough that a waiting request is not kept a quarter hour.
pub const DEFAULT_IDLE_WINDOW_S: u64 = 60;
/// Under 2 % of one core: a VM's idle desktop, a loaded AI model nobody asks, a sleeping keeper (measured ~0-1 %).
pub const DEFAULT_IDLE_BUSY_PCT: u64 = 2;
/// A waiting request reports once a minute.
pub const DEFAULT_WAIT_REPORT_S: u64 = 60;
/// A waiting request gives up after 10 minutes: CHOSEN, not measured (the longest legitimate wait was never
/// measured), far under the waits nobody ended (18 min, 45 min, 3 h); a caller with more time sets the key.
pub const DEFAULT_WAIT_LIMIT_S: u64 = 600;
/// The words that open every give-up line, memory or cores, here and in every program that waits on its own (forge):
/// a caller tells « the machine was busy » from « refused » by them alone. ⚠️ ONE copy: read it, never retype it.
pub const GAVE_UP: &str = "gave up after ";

/// THE TRINITY, rule 3: has a request that began waiting `waited_ms` ago reached its limit? Then it gives up.
pub fn wait_over(limit_s: u64, waited_ms: u128) -> bool {
    waited_ms >= u128::from(limit_s) * 1000
}

/// How long until the limit (ms, 0 once reached): the wait wakes then, from the kernel's timer, never a poll.
pub fn until_limit_ms(limit_s: u64, waited_ms: u128) -> u64 {
    u64::try_from((u128::from(limit_s) * 1000).saturating_sub(waited_ms)).unwrap_or(u64::MAX)
}

/// A job may hold the room this long before any waiting request may stop it: CHOSEN, not measured (a build takes
/// minutes, a bench pass under an hour; an endless server or a hung job is exactly what it ends).
pub const DEFAULT_HOLD_LIMIT_S: u64 = 3600;

/// NOTHING HOLDS THE ROOM FOREVER: has a job held its entry `held_ms` long (the entry file's age: written ONCE at
/// admission) past `limit_s`? Unreadable age = not judged overtime (its idle stop still applies).
pub fn overtime(limit_s: u64, held_ms: Option<u128>) -> bool {
    held_ms.is_some_and(|h| h >= u128::from(limit_s) * 1000)
}

/// What a live job's `.needs` mark protects. 🛑 NO EXEMPTION, EVER (operator, 2026-12-20: « an exception is the door
/// open to bugs and to misreadings »): a job in use is told apart from an abandoned one by a FACT, the need a live
/// job declares, never by a name spared in a file. A need is a claim with the same bound as any hold: past
/// `hold-limit-s` its holder's needs protect nothing more (a hung needer never pins a job forever).
pub fn claims(needs: Vec<String>, holder_overtime: bool) -> Vec<String> {
    if holder_overtime { Vec::new() } else { needs }
}

/// NOTHING WAITS ON A JOB'S GOOD WILL: a job asked to give way more than `grace_s` ago and still there is
/// STOPPED by the waiting request itself (its kernel job). Never a lease: its memory lives outside any process,
/// only its release command gives it back (a release that failed keeps the lease, named).
pub fn must_force(asked_s: Option<u64>, grace_s: u64, lease: bool) -> bool {
    !lease && plan::overdue(asked_s, grace_s)
}

/// What a waiting request does about one job this turn (`force_step`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Force {
    /// Stop it now, through the kernel.
    Now,
    /// Look again in this many ms (its grace ends then).
    In(u64),
    /// Nothing: not asked by this request, already stopped, a lease, or its mark unreadable.
    Nothing,
}

/// One turn of a waiting request over one job (`asked`: by THIS request; `forced`: already stopped by it). ⚠️ Once
/// per job: a second stop names it twice and may hit whatever took its pid. A lease is never stopped, so never
/// woken for.
pub fn force_step(asked: bool, forced: bool, asked_s: Option<u64>, grace_s: u64, lease: bool) -> Force {
    if !asked || forced || lease {
        return Force::Nothing;
    }
    if must_force(asked_s, grace_s, lease) {
        return Force::Now;
    }
    asked_s.map_or(Force::Nothing, |a| Force::In(grace_s.saturating_sub(a).saturating_add(1).saturating_mul(1000)))
}

/// When a job held `held_ms` becomes overtime (ms, `None` = already is or age unreadable): the wait wakes then,
/// from the kernel's timer, so a request never sleeps past the moment a job became stoppable.
pub fn until_overtime(limit_s: u64, held_ms: Option<u128>) -> Option<u64> {
    let left = (u128::from(limit_s) * 1000).checked_sub(held_ms?)?;
    (left > 0).then(|| u64::try_from(left).unwrap_or(u64::MAX))
}

/// What `admit run` does when its job is asked to give way: `true` = its owner promised `yields` (it gave way and
/// starts again once there is room); `false` = stopped for good (idle, overtime, or `--stops-when-idle`): its
/// owner starts it again when needed, `admit run` never does.
pub fn restarts_when_asked(yields: bool, idle_stop: bool) -> bool {
    yields && !idle_stop
}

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
            idle_window_s: DEFAULT_IDLE_WINDOW_S,
            idle_busy_pct: DEFAULT_IDLE_BUSY_PCT,
            wait_report_s: DEFAULT_WAIT_REPORT_S,
            wait_limit_s: DEFAULT_WAIT_LIMIT_S,
            idle_stop: true,
            hold_limit_s: DEFAULT_HOLD_LIMIT_S,
            backfill: true,
        }
    }
}

/// Parses the machine file. Lines: `floor-mb <MB>` (once), `learn-first-mb <MB>` (once), `reserve-cores <n>` (once),
/// `reserve <process name> <cap MB>` (any number),
/// `#` comments, blank lines. An unknown key, a repeated `floor-mb` or a bad number is a named refusal,
/// never a default (a typo would otherwise silently drop a reserve).
/// The machine file's own keys; with `plan::POLICY_KEYS`, every key the file accepts. ⚠️ ONE list: the parser's
/// refusal names them from here and `docs_tests` holds DESIGN.md and README.md to it.
pub const MACHINE_KEYS: [&str; 11] = ["floor-mb", "learn-first-mb", "reserve", "reserve-cores", "idle-window-s", "idle-busy-pct", "wait-report-s", "idle-stop", "backfill", "wait-limit-s", "hold-limit-s"];

pub fn parse_settings(text: &str) -> Result<Settings, String> {
    let mut s = Settings::default();
    let mut floor_seen = false;
    let mut learn_seen = false;
    let mut cores_seen = false;
    let mut once = [false; 7];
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
            ["idle-stop", "no"] => {
                return Err(format!("line {}: idle-stop no would let an idle job hold memory forever, never allowed: a job in use is the one a live job `--needs`", i + 1))
            }
            // 🛑 NO EXEMPTION, EVER (operator, 2026-12-20): refused by name, so a file written for an older admit says why.
            ["hold-exempt", ..] => {
                return Err(format!("line {}: hold-exempt is refused: no job is ever spared by name; a job in use is protected by the `--needs` of the live job that uses it", i + 1))
            }
            [k @ ("idle-stop" | "backfill"), v] => {
                let on = match *v {
                    "yes" => true,
                    "no" => false,
                    _ => return Err(format!("line {}: {k} is yes or no, not « {v} »", i + 1)),
                };
                let (slot, seen) = if *k == "idle-stop" { (&mut s.idle_stop, &mut once[3]) } else { (&mut s.backfill, &mut once[4]) };
                if *seen {
                    return Err(format!("line {}: {k} given twice", i + 1));
                }
                *slot = on;
                *seen = true;
            }
            [k @ ("idle-window-s" | "idle-busy-pct" | "wait-report-s" | "wait-limit-s" | "hold-limit-s"), v] => {
                let n = v.parse::<u64>().map_err(|_| format!("line {}: « {v} » is not a number", i + 1))?;
                let (slot, seen) = match *k {
                    "idle-window-s" => (&mut s.idle_window_s, &mut once[0]),
                    "idle-busy-pct" => (&mut s.idle_busy_pct, &mut once[1]),
                    "wait-report-s" => (&mut s.wait_report_s, &mut once[2]),
                    "hold-limit-s" => (&mut s.hold_limit_s, &mut once[6]),
                    _ => (&mut s.wait_limit_s, &mut once[5]),
                };
                if *seen {
                    return Err(format!("line {}: {k} given twice", i + 1));
                }
                if *k == "idle-window-s" && n == 0 {
                    return Err(format!("line {}: idle-window-s 0 would call every job idle", i + 1));
                }
                if *k == "idle-busy-pct" && n > 100 {
                    return Err(format!("line {}: idle-busy-pct is a share of one core, 0 to 100", i + 1));
                }
                if *k == "hold-limit-s" && n == 0 {
                    return Err(format!("line {}: hold-limit-s 0 would stop every job at once", i + 1));
                }
                if *k == "wait-limit-s" && n == 0 {
                    return Err(format!("line {}: wait-limit-s 0 would be an endless wait, never allowed", i + 1));
                }
                *slot = n;
                *seen = true;
            }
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
    /// `true` (DESIGN.md section 12): when it is measured IDLE, ANY waiting request may ask it to stop, whatever
    /// both ranks, unless that request NEEDS it; its owner starts it again the day it is needed (a VM between
    /// benches, a loaded model nobody asks). Implies `yields`. Token `i`: a reader that predates it fails the rank,
    /// so it counts the job whole and never asks it: the safe direction.
    pub idle_stop: bool,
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
    let token = if rank.idle_stop { 'i' } else if rank.yields { 'y' } else { 'n' };
    format!("{max_mb}+{beside_mb} {key} ^{}{token} {cores}{}\n", rank.priority, clean_name(name))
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
    let (yields, idle_stop) = match y {
        "y" => (true, false),
        "n" => (false, false),
        "i" => (true, true),
        _ => return None,
    };
    Some(Rank { priority: p.parse().ok()?, yields, idle_stop })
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
/// `outside` (DESIGN.md section 12, BACKFILL): the claimant waits only for memory held OUTSIDE the door (no job of
/// the door can give it room), so its claim must not hold back a smaller request that fits NOW: it is written
/// `^<p>o`, which no reader counts (a reader that predates it fails the rank and drops the claim, the same).
/// 🛑 2026-12-17: a build waiting 25 min for a RAM disk to shrink held, by its claim, a VM that fitted.
pub fn claim_line(want_mb: u64, priority: u8, name: &str, outside: bool) -> String {
    format!("{want_mb} ^{priority}{} {}\n", if outside { 'o' } else { 'n' }, clean_name(name))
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
    /// Measured idle (`is_idle`): stopping it loses nothing.
    pub idle: bool,
    /// A LIVE job of the door needs it (its `.needs` mark names it): never stopped, whoever asks.
    pub needed: bool,
    /// The WAITING request itself names it (`Request::needs`): its LAST resort, asked only when stopping every
    /// other allowed job would not make room. 🛑 2026-12-19: an absolute ban here deadlocked the door (a build
    /// waiting forever for the room its own idle zone held, the bench behind it 4 h). NEVER make it absolute
    /// again: `own_need_is_a_last_resort_never_a_deadlock` replays that day. Its reason stays: while any other
    /// plan exists, the zone is kept (18/12: a waiting build emptied its zone, then refilled it).
    pub own: bool,
    /// Held past `hold-limit-s` (`overtime`): any waiting request may stop it, busy or not.
    pub overtime: bool,
}

/// Is a job idle? `first`/`now` = (unix ms, the job's processor time in ms). `None` = not measured long enough yet
/// (then nobody is stopped on a guess). Idle = it used less than `busy_pct` % of ONE core over at least `window_ms`.
/// ⚠️ Processor time is the kernel's own count (a job object's accounting, a cgroup's `cpu.stat`): never a name,
/// never a list of « idle programs ». A time going backwards (another job reusing the key) = `None`.
pub fn is_idle(first: (u64, u64), now: (u64, u64), window_ms: u64, busy_pct: u64) -> Option<bool> {
    let elapsed = now.0.checked_sub(first.0)?;
    let used = now.1.checked_sub(first.1)?;
    if elapsed < window_ms.max(1) {
        return None;
    }
    Some(used.saturating_mul(100) < busy_pct.saturating_mul(elapsed))
}

/// One turn of idle measurement for one opted-in job: idle now, the window's first sample to keep, and when an
/// undecided or busy job can be judged again (the wait wakes then). `first` = `None` the first time: the window
/// starts now. Busy = a new window from now; a time that went back = a new window from now too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleStep {
    pub idle: bool,
    pub first: (u64, u64),
    pub look_in_ms: Option<u64>,
}

pub fn idle_step(first: Option<(u64, u64)>, now: (u64, u64), window_ms: u64, busy_pct: u64) -> IdleStep {
    let first = first.unwrap_or(now);
    match is_idle(first, now, window_ms, busy_pct) {
        Some(true) => IdleStep { idle: true, first, look_in_ms: None },
        Some(false) => IdleStep { idle: false, first: now, look_in_ms: Some(window_ms) },
        None => IdleStep {
            idle: false,
            first: if now.1 < first.1 { now } else { first },
            look_in_ms: Some(first.0.saturating_add(window_ms).saturating_sub(now.0).max(1)),
        },
    }
}

/// When a waiting request looks again at one opted-in job: its step's own time, or, when its processor time was
/// unreadable this turn (`None`), after one window. 2026-12-17 (Linux CI): a job read just after its start, before
/// systemd had made its scope, was unreadable once and never read again; the request waited until it ended.
pub fn idle_look(step: Option<&IdleStep>, window_ms: u64) -> Option<u64> {
    match step {
        Some(s) => s.look_in_ms,
        None => Some(window_ms.max(1)),
    }
}

/// The ancestors of process `me` (parent first), as far as the chain is TRUE: a parent that started after its
/// child is another process that took a dead parent's pid (Windows keeps the dead parent's id), and ends the
/// walk. A request never counts, waits for or asks to yield its own ancestors: when one is a door job its ceiling
/// already holds this request's memory (Windows nested job, Linux scope). 2026-12-17: a test run inside a
/// forge job started a build that waited for its own grandparent, forever. At most 64 levels.
pub fn ancestors(me: u32, parent_of: &dyn Fn(u32) -> Option<u32>, start_of: &dyn Fn(u32) -> Option<u64>) -> Vec<u32> {
    let mut out = Vec::new();
    let mut cur = me;
    while out.len() < 64 {
        let Some(p) = parent_of(cur).filter(|p| *p != 0 && *p != cur && *p != me && !out.contains(p)) else { break };
        match (start_of(p), start_of(cur)) {
            (Some(sp), Some(sc)) if sp <= sc => out.push(p),
            _ => break,
        }
        cur = p;
    }
    out
}

/// What opening a ledger process said (`os::alive`): running with its start (None = times unreadable), ended, not
/// there at all, or there but REFUSED to this reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opened {
    Running(Option<u64>),
    Exited,
    Gone,
    Denied,
}

/// Whether a ledger entry's process (`pid`-`start`) still lives. 🛑 REFUSED is not DEAD (2026-12-17): a process
/// the admin door started (Task Scheduler S4U, elevated) cannot be opened by a plain reader; read as dead, its
/// entry was REMOVED by the next build's door, and the fake PC disk's 5.5 GB lease stopped being counted. Refused
/// ⇒ the start read WITHOUT opening (`listed`: the OS's process list) decides; unreadable too ⇒ alive (counted:
/// the safe direction for a memory door, never a silent removal).
pub fn same_process(opened: Opened, listed: Option<u64>, start: u64) -> bool {
    match opened {
        Opened::Running(s) => s == Some(start),
        Opened::Exited | Opened::Gone => false,
        Opened::Denied => listed.is_none_or(|l| l == start),
    }
}

/// Whether a ledger entry's job lives. 🛑 Its LIFE LOCK decides first (2026-12-17): the owner of the entry holds a
/// kernel lock on the entry file for exactly its Hold's life (`os::hold_entry`; the kernel drops it when the owner
/// dies, crash included), so a held lock = alive, never guessed. Free or unreadable (an owner built before the lock,
/// a dead owner, a file this reader cannot open) = the pid's own answer (`pid_alive`, asked only then). Paid: the fake
/// PC lease's entry went from the ledger every few minutes while its process lived, 5.5 GB held by nobody counted.
pub fn entry_alive(lock_held: Option<bool>, pid_alive: impl FnOnce() -> bool) -> bool {
    lock_held == Some(true) || pid_alive()
}

/// Whether a waiting request (re)writes its claim: none written yet, or its « outside only » mark changed.
/// 🛑 Never at every turn: each write wakes every waiter (two waiters would wake each other forever).
pub fn claim_rewrite(written: Option<bool>, outside_only: bool) -> bool {
    written != Some(outside_only)
}

/// Whether a waiting request says now what it waits for: every `every_s` seconds (0 = never), never before it
/// has waited that long.
pub fn report_due(every_s: u64, since_report_ms: u128, since_begin_ms: u128) -> bool {
    let every = u128::from(every_s) * 1000;
    every_s > 0 && since_report_ms >= every && since_begin_ms >= every
}

/// Whether the wait also re-decides every `OUTSIDE_RECHECK`: memory held OUTSIDE the door (no kernel tells when it
/// comes back), or a claim that waits for nothing but that memory.
pub fn waits_outside(next: Next, outside_only: bool) -> bool {
    next == Next::WaitForMemory || outside_only
}

/// One distribution's `head -v -n 1` answer, per unit in `units` order: (memory MB of `memory.current`, processor
/// ms of `cpu.stat`); `None` = that file absent from the answer (then counted whole, never called idle).
pub fn wsl_unit_reads(units: &[&str], text: &str) -> Vec<(Option<u64>, Option<u64>)> {
    let mem = parse_head_blocks(text);
    let cpu = parse_cpu_blocks(text);
    let find = |blocks: &[(String, u64)], file: String| blocks.iter().find(|(f, _)| *f == file).map(|(_, v)| *v);
    units.iter().map(|u| (find(&mem, wsl_unit_cgroup_file(u)), find(&cpu, wsl_unit_cpu_file(u)))).collect()
}

/// The read of `unit` in `distro` among those measured this turn; `(None, None)` when it was not.
pub fn unit_read(reads: &[((String, String), (Option<u64>, Option<u64>))], distro: &str, unit: &str) -> (Option<u64>, Option<u64>) {
    reads.iter().find(|((d, u), _)| d == distro && u == unit).map_or((None, None), |(_, r)| *r)
}

/// BACKFILL (DESIGN.md section 12): could the door's own jobs ever make room for this request? Room if every one of
/// them ended = memory left + what they hold now. No: it waits only for memory held OUTSIDE the door, so its claim
/// must hold back no smaller request that fits now (`claim_line(.., outside: true)`). Unreadable use = counted as
/// nothing coming back (the safe direction: the claim then holds as before).
pub fn door_cannot_help(left_mb: Option<u64>, door: &[Held], floor_mb: u64, want_mb: u64) -> bool {
    let Some(left) = left_mb else { return false };
    let back: u64 = door.iter().map(|h| h.used_mb.unwrap_or(0)).fold(0, u64::saturating_add);
    want_mb.saturating_add(floor_mb) > left.saturating_add(back)
}

/// A unit's processor time from `cpu.stat` read by `head -v -n 1` (first line `usage_usec <n>`), in ms, by file.
pub fn parse_cpu_blocks(text: &str) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut file: Option<&str> = None;
    for line in text.lines() {
        if let Some(f) = line.strip_prefix("==> ").and_then(|l| l.strip_suffix(" <==")) {
            file = Some(f);
        } else if let Some(f) = file.take() {
            if let Some(us) = line.strip_prefix("usage_usec ").and_then(|v| v.trim().parse::<u64>().ok()) {
                out.push((f.to_string(), us / 1000));
            }
        }
    }
    out
}

/// The `cpu.stat` of a WSL unit (same unit naming as `wsl_unit_cgroup_file`).
pub fn wsl_unit_cpu_file(unit: &str) -> String {
    wsl_unit_cgroup_file(unit).replace("/memory.current", "/cpu.stat")
}

/// A LEASE mark (`<entry>.lease`, DESIGN.md section 12): the MB of memory the entry holds OUTSIDE any process
/// (a disk image in a RAM disk). One integer; anything else = `None` (then the entry counts as a plain job).
pub fn parse_lease(text: &str) -> Option<u64> {
    text.trim().parse().ok()
}

/// A NEEDS mark (`<entry>.needs`, DESIGN.md section 12): the names of the jobs a live job needs, one per line,
/// cleaned like a ledger name; empty lines dropped.
pub fn parse_needs(text: &str) -> Vec<String> {
    text.lines().map(clean_name).map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).collect()
}

/// A job is NEEDED, so never asked to stop for idleness or rank, when the waiting request names it OR when any LIVE
/// job of the door names it (`live`: their `.needs` marks). 🛑 2026-12-17: the fake PC's disk lease, needed by the
/// chain using it, was asked to go by a build that did not know it (only the asker's own needs were read).
pub fn is_needed(name: &str, own: &[&str], live: &[Vec<String>]) -> bool {
    own.contains(&name) || live.iter().any(|n| n.iter().any(|x| x == name))
}

/// The line a waiting request writes every `wait-report-s` (DESIGN.md section 12): what it asks, for how long it
/// has waited, and who holds the room, so a long wait is never silent.
pub fn waiting_report(name: &str, want_mb: u64, waited_s: u64, refusal: &Refusal) -> String {
    format!("admit: {name} ({want_mb} MB) has waited {} min {} s: {refusal}", waited_s / 60, waited_s % 60)
}

/// Which running jobs to ask to give way so a job of `want_mb` at `priority` fits, or `None` when even all of
/// them would not make room (then nobody is stopped for nothing). Only jobs that YIELD and matter LESS are
/// asked; the least important first, then the youngest (it lost the least work), and no more than needed.
/// Stopping one frees its whole entry: what it uses comes back to `left`, what it may still take leaves the sum.
pub fn yield_plan(left_mb: Option<u64>, held: &[Held], floor_mb: u64, want_mb: u64, priority: u8, candidates: &[Candidate]) -> Option<Vec<usize>> {
    let base = left_mb?;
    let fits = |gone: &[usize]| {
        let freed: u64 = gone.iter().map(|&i| held[i].used_mb.unwrap_or(0)).sum();
        let rest: Vec<Held> = held.iter().enumerate().filter(|(i, _)| !gone.contains(i)).map(|(_, h)| h.clone()).collect();
        admit(Some(base.saturating_add(freed)), &rest, floor_mb, want_mb).is_ok()
    };
    // Asked: a job that yields and matters less, OR (2026-12-20, NOTHING HOLDS THE ROOM FOREVER) ANY job measured idle
    // or held past `hold-limit-s`, whatever its rank and WITHOUT its consent; never one a live job needs, and NEVER a
    // job spared by name (2026-12-20: no exemption, ever). ⚠️ NEVER bring back an opt-in here: a job that did not opt
    // in held its room forever. The request's OWN needs come last of all (`Candidate::own`); then idle ones first
    // (nothing is lost), then overtime ones, then the least important, then the youngest.
    let idle = |c: &Candidate| c.idle;
    let over = |c: &Candidate| c.overtime;
    let mut order: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| !c.needed && c.held < held.len() && (idle(c) || over(c) || (c.rank.yields && c.rank.priority < priority)))
        .collect();
    order.sort_by(|a, b| a.own.cmp(&b.own).then(idle(b).cmp(&idle(a))).then(over(b).cmp(&over(a))).then(a.rank.priority.cmp(&b.rank.priority)).then(b.born.cmp(&a.born)).then(a.held.cmp(&b.held)));
    let mut chosen = Vec::new();
    for c in order {
        chosen.push(c.held);
        if fits(&chosen) {
            // 🛑 THE STRICT MINIMUM (2026-12-20): a job the room does not need is never stopped. Paid: an idle job
            // holding a few MB (a pass that only declares the VM it uses) came first in the idle order, so it was
            // stopped with the job that really made the room, and its pass died for nothing. Each chosen job whose
            // stop is not needed is dropped (more stopped never makes less room: what stays is each one needed).
            let mut k = 0;
            while k < chosen.len() {
                let without: Vec<usize> = chosen.iter().enumerate().filter(|(j, _)| *j != k).map(|(_, &i)| i).collect();
                if fits(&without) { chosen.remove(k); } else { k += 1; }
            }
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

    /// 2026-12-20: the fake PC disk's lease waited for room above the floor, never registered, 5.5 GB uncounted.
    #[test]
    fn a_lease_is_never_listed_as_work() {
        assert!(listed_as_work(1, 2, false));
        assert!(!listed_as_work(1, 2, true), "a lease is memory declared, no work");
        assert!(!listed_as_work(2, 2, false), "below means strictly below");
        assert!(listed_as_work(254, u8::MAX, false));
    }

    #[test]
    fn a_lease_is_admitted_whatever_the_room_a_job_is_not() {
        let held = [Held { name: "build".into(), max_mb: 6000, used_mb: Some(1000) }];
        assert!(admit_request(Some(1341), &held, 3072, 0, true).is_ok(), "a lease: its memory is already taken");
        assert!(admit_request(None, &[], 3072, 5476, true).is_ok(), "memory unreadable: a lease is still counted");
        assert!(admit_request(Some(1341), &held, 3072, 0, false).is_err(), "a job asking nothing still needs the floor");
        assert!(admit_request(Some(8073), &held, 3072, 1, false).is_ok(), "a job that fits");
        assert!(admit_request(Some(8072), &held, 3072, 1, false).is_err(), "one MB short");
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
        // The floor without a machine file is sized on the RAM: an eighth, at most 3072, 3072 when unreadable.
        assert_eq!(default_floor_mb(Some(2048)), 256, "a 2 GB machine keeps room for its jobs");
        assert_eq!(default_floor_mb(Some(16384)), 2048);
        assert_eq!(default_floor_mb(Some(24576)), DEFAULT_FLOOR_MB, "24 GB: exactly the old floor");
        assert_eq!(default_floor_mb(Some(32768)), DEFAULT_FLOOR_MB, "never above the old floor");
        assert_eq!(default_floor_mb(None), DEFAULT_FLOOR_MB);
        assert_eq!(default_floor_mb(Some(0)), DEFAULT_FLOOR_MB, "RAM read as 0 = unreadable, never a 0 floor");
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
mod liveness_tests {
    use super::*;

    #[test]
    fn a_process_refused_to_this_reader_is_not_dead() {
        // Opened: its own start decides, the list is never asked.
        assert!(same_process(Opened::Running(Some(7)), None, 7));
        assert!(!same_process(Opened::Running(Some(8)), Some(7), 7));
        assert!(!same_process(Opened::Running(None), Some(7), 7));
        // Ended or not there: dead, whatever the list says.
        assert!(!same_process(Opened::Exited, Some(7), 7));
        assert!(!same_process(Opened::Gone, Some(7), 7));
        // Refused (2026-12-17, the admin door's lease): the list's start decides; another start = the pid reused.
        assert!(same_process(Opened::Denied, Some(7), 7));
        assert!(!same_process(Opened::Denied, Some(8), 7));
        // Refused and the list unreadable: counted, never removed in silence.
        assert!(same_process(Opened::Denied, None, 7));
    }

    #[test]
    fn a_held_life_lock_is_alive_whatever_the_pid_says() {
        // Held: alive, and the pid is never asked (a reader that cannot open the process must not decide).
        assert!(entry_alive(Some(true), || panic!("the pid asked although the lock answered")));
        // Free or unreadable: the pid decides, both ways.
        assert!(!entry_alive(Some(false), || false));
        assert!(entry_alive(Some(false), || true));
        assert!(!entry_alive(None, || false));
        assert!(entry_alive(None, || true));
    }
}

#[cfg(test)]
mod idle_tests {
    use super::*;

    fn held3() -> Vec<Held> {
        vec![
            Held { name: "bench VM".into(), max_mb: 2_600, used_mb: Some(2_600) },
            Held { name: "build".into(), max_mb: 4_000, used_mb: Some(4_000) },
            Held { name: "fake PC disk".into(), max_mb: 5_500, used_mb: Some(5_500) },
        ]
    }

    #[test]
    fn an_idle_job_is_stopped_whatever_its_rank_and_a_needed_one_never() {
        let i = Rank { priority: 2, yields: true, idle_stop: true };
        let busy = Rank { priority: 0, yields: true, idle_stop: false };
        let c = |held, rank, idle, needed| Candidate { held, rank, born: held as u64, idle, needed, own: false, overtime: false };
        // A rank-2 idle VM goes for a rank-0 request; the busy build (rank 0, not less than 0) stays.
        let plan = yield_plan(Some(3_000), &held3(), 3_000, 2_000, 0, &[c(0, i, true, false), c(1, busy, false, false)]);
        assert_eq!(plan, Some(vec![0]));
        // The same VM measured BUSY: nothing to ask, the request waits for it.
        assert_eq!(yield_plan(Some(3_000), &held3(), 3_000, 2_000, 0, &[c(0, i, false, false), c(1, busy, false, false)]), None);
        // Idle but NEEDED by a live job: never stopped, whoever asks.
        assert_eq!(yield_plan(Some(3_000), &held3(), 3_000, 2_000, 0, &[c(0, i, true, true)]), None);
        // Idle and never accepted to be stopped (no `i`): stopped all the same since 2026-12-20 (its consent is never
        // asked: nothing holds the room forever).
        let plain = Rank { priority: 0, yields: false, idle_stop: false };
        assert_eq!(yield_plan(Some(3_000), &held3(), 3_000, 2_000, 1, &[c(0, plain, true, false)]), Some(vec![0]));
        // Idle first, before a less important busy job that yields: nothing is lost.
        let low = Rank { priority: 0, yields: true, idle_stop: false };
        assert_eq!(yield_plan(Some(3_000), &held3(), 3_000, 2_000, 2, &[c(1, low, false, false), c(0, i, true, false)]), Some(vec![0]));
    }

    /// 🛑 2026-12-19, replayed: the coquille build (rank 1, 5 606 MB) waited 4 h. Its own idle zone lease (4 397 MB)
    /// was banned from stopping, the foreign load (rank 1, busy) never yields to an equal: nothing could move.
    #[test]
    fn own_need_is_a_last_resort_never_a_deadlock() {
        let h = |name: &str, max_mb: u64, used_mb: Option<u64>| Held { name: name.into(), max_mb, used_mb };
        let zone = Rank { priority: 0, yields: false, idle_stop: true };
        let probe = Rank { priority: 1, yields: true, idle_stop: false };
        let held = [h("coquille build zone", 4_397, Some(4_397)), h("foreign load probe", 2_983, Some(2))];
        let z = Candidate { held: 0, rank: zone, born: 1, idle: true, needed: false, own: true, overtime: false };
        let p = Candidate { held: 1, rank: probe, born: 2, idle: false, needed: false, own: false, overtime: false };
        assert!(admit(Some(8_066), &held, 3_072, 5_606).is_err(), "the day's numbers: it did not fit");
        assert_eq!(yield_plan(Some(8_066), &held, 3_072, 5_606, 1, &[z, p]), Some(vec![0]), "its own zone goes, last resort");
        // The reason of the rule stays: another job that frees enough goes INSTEAD of the request's own zone.
        let other = Candidate { held: 2, rank: zone, born: 3, idle: true, needed: false, own: false, overtime: false };
        let held3 = [held[0].clone(), held[1].clone(), h("idle VM", 4_000, Some(4_000))];
        assert_eq!(yield_plan(Some(8_066), &held3, 3_072, 5_606, 1, &[z, p, other]), Some(vec![2]));
        // Needed by a LIVE job: still never stopped (a running chain's disk).
        let zl = Candidate { needed: true, ..z };
        assert_eq!(yield_plan(Some(8_066), &held, 3_072, 5_606, 1, &[zl, p]), None);
    }

    /// THE CLASS « a door rule leaves a request waiting while a plan exists » (2026-12-19). Oracle = brute force
    /// over every subset of the jobs the CONTRACT allows to stop (DESIGN.md section 12, written here from the
    /// contract, never from `yield_plan`): idle and accepting it, or yielding and less important; never one a
    /// live job needs. 🛑 Any future rule that filters, orders or bans candidates MUST keep these four true:
    /// a plan exists ⇒ `Some`; the plan fits; never a needed job; the request's own needs only when no plan
    /// without them exists.
    #[test]
    fn a_waiting_request_gets_a_plan_whenever_one_exists() {
        let h = |name: &str, max_mb: u64, used_mb: Option<u64>| Held { name: name.into(), max_mb, used_mb };
        let mut seed: u64 = 0x2026_1219;
        let mut next = |m: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % m
        };
        for _ in 0..4_000 {
            let n = 1 + next(5) as usize;
            let held: Vec<Held> = (0..n)
                .map(|i| {
                    let max = 100 + next(5_000);
                    h(&format!("j{i}"), max, Some(next(max + 1)))
                })
                .collect();
            let cands: Vec<Candidate> = (0..n)
                .map(|i| Candidate {
                    held: i,
                    rank: Rank { priority: next(3) as u8, yields: next(2) == 0, idle_stop: next(2) == 0 },
                    born: next(1_000),
                    idle: next(2) == 0,
                    needed: next(4) == 0,
                    own: next(3) == 0,
                    overtime: next(3) == 0,
                })
                .collect();
            let (left, floor, want, prio) = (next(12_000), next(3_000), 1 + next(8_000), next(3) as u8);
            // 2026-12-20: idle or overtime = stoppable by anyone, WITHOUT the job's consent; no job is spared by name.
            let allowed = |c: &Candidate| !c.needed && (c.idle || c.overtime || (c.rank.yields && c.rank.priority < prio));
            let fits = |gone: &[usize]| {
                let freed: u64 = gone.iter().map(|&i| held[i].used_mb.unwrap_or(0)).sum();
                let rest: Vec<Held> = (0..n).filter(|i| !gone.contains(i)).map(|i| held[i].clone()).collect();
                admit(Some(left + freed), &rest, floor, want).is_ok()
            };
            let exists = |no_own: bool| {
                let pool: Vec<usize> = cands.iter().filter(|c| allowed(c) && !(no_own && c.own)).map(|c| c.held).collect();
                (1u32..1 << pool.len()).any(|m| fits(&pool.iter().enumerate().filter(|(b, _)| m >> b & 1 == 1).map(|(_, &i)| i).collect::<Vec<_>>()))
            };
            if fits(&[]) {
                continue;
            }
            let plan = yield_plan(Some(left), &held, floor, want, prio, &cands);
            match plan {
                None => assert!(!exists(false), "a plan exists but the request waits forever: {held:?} {cands:?} left {left} floor {floor} want {want} prio {prio}"),
                Some(p) => {
                    assert!(fits(&p), "the plan does not make room: {p:?}");
                    assert!(p.iter().all(|&i| allowed(&cands[i])), "the plan stops a job the contract protects: {p:?} {cands:?}");
                    for &i in &p {
                        let without: Vec<usize> = p.iter().copied().filter(|&j| j != i).collect();
                        assert!(!fits(&without), "the plan stops {i}, which the room does not need: {p:?} {held:?} left {left} floor {floor} want {want}");
                    }
                    if exists(true) {
                        assert!(p.iter().all(|&i| !cands[i].own), "its own need stopped while another plan exists: {p:?} {cands:?}");
                    }
                }
            }
        }
    }

    /// 2026-12-20, pass 1797766363: a pass declared the VM it used through an idle job of a few MB; the waiting
    /// request stopped that job with the build zone that really made the room, and the pass died. A plan keeps only
    /// the stops the room needs; a need holds no longer than its holder's hold limit.
    #[test]
    fn a_plan_never_stops_a_job_the_room_does_not_need_and_a_need_expires_with_its_holder() {
        let held = [
            Held { name: "bench pass".into(), max_mb: 16, used_mb: Some(4) },
            Held { name: "bench VM".into(), max_mb: 2_600, used_mb: Some(2_600) },
            Held { name: "build zone".into(), max_mb: 4_677, used_mb: Some(4_677) },
        ];
        let r = Rank { priority: 2, yields: false, idle_stop: false };
        let c = |held, needed| Candidate { held, rank: r, born: held as u64, idle: true, needed, own: false, overtime: false };
        // The pass (idle, 4 MB) comes first in the idle order, yet only the zone makes the room.
        assert_eq!(yield_plan(Some(1_000), &held, 500, 4_600, 2, &[c(0, false), c(1, true), c(2, false)]), Some(vec![2]));
        // Both needed to make the room: both kept in the plan.
        assert_eq!(yield_plan(Some(1_000), &held, 500, 7_000, 2, &[c(0, false), c(1, false), c(2, false)]).map(|mut p| { p.sort(); p }), Some(vec![1, 2]));
        assert_eq!(claims(vec!["bench VM".into()], false), vec!["bench VM".to_string()]);
        assert!(claims(vec!["bench VM".into()], true).is_empty(), "a hung needer pinned a job forever");
    }

    #[test]
    fn idle_is_measured_over_a_window_by_the_kernels_processor_time() {
        // 60 s window, 2 % of one core = 1.2 s of processor time.
        assert_eq!(is_idle((0, 0), (59_999, 0), 60_000, 2), None, "not measured long enough");
        assert_eq!(is_idle((0, 0), (60_000, 1_199), 60_000, 2), Some(true));
        assert_eq!(is_idle((0, 0), (60_000, 1_200), 60_000, 2), Some(false));
        assert_eq!(is_idle((0, 500), (60_000, 400), 60_000, 2), None, "processor time going backwards: not this job");
        assert_eq!(is_idle((10, 0), (5, 0), 60_000, 2), None);
    }

    #[test]
    fn the_idle_stop_token_round_trips_and_an_older_reader_counts_it_whole() {
        let rank = Rank { priority: 2, yields: true, idle_stop: true };
        let line = ledger_line(2_600, 0, "-", rank, None, "bench VM");
        assert_eq!(line, "2600+0 - ^2i bench VM\n");
        assert_eq!(parse_ledger_line(&line).map(|e| e.rank), Some(rank));
        // An older reader: `i` is no rank to it, so the token stays in the name and the rank is 0, never asked.
        assert_eq!(parse_rank("^2x"), None);
    }

    #[test]
    fn a_claim_waiting_only_for_outside_memory_holds_back_no_one() {
        let out = claim_line(4_000, 2, "build", true);
        assert_eq!(out, "4000 ^2o build\n");
        assert_eq!(parse_claim_line(&out), None, "never counted: backfill");
        assert_eq!(parse_claim_line(&claim_line(4_000, 2, "build", false)), Some((4_000, 2, "build".into())));
    }

    #[test]
    fn the_three_idle_keys_are_read_once_and_bounded() {
        let s = parse_settings("idle-window-s 30\nidle-busy-pct 5\nwait-report-s 0\n").unwrap();
        assert_eq!((s.idle_window_s, s.idle_busy_pct, s.wait_report_s), (30, 5, 0));
        let d = parse_settings("").unwrap();
        assert_eq!((d.idle_window_s, d.idle_busy_pct, d.wait_report_s), (60, 2, 60));
        assert!(parse_settings("idle-window-s 0\n").is_err());
        assert!(parse_settings("idle-busy-pct 101\n").is_err());
        assert!(parse_settings("wait-report-s 5\nwait-report-s 6\n").is_err());
        assert!(parse_settings("idle-window-s x\n").is_err());
    }

    #[test]
    fn a_request_the_door_cannot_help_is_told_apart() {
        let door = [Held { name: "build".into(), max_mb: 4_000, used_mb: Some(3_000) }];
        // 2 000 left + 3 000 back if the build ends = 5 000 >= 4 000 + 1 000: the door can help.
        assert!(!door_cannot_help(Some(2_000), &door, 1_000, 4_000));
        assert!(door_cannot_help(Some(2_000), &door, 1_000, 4_001));
        assert!(!door_cannot_help(None, &door, 1_000, 99_999), "unreadable: the claim holds");
        let unread = [Held { name: "x".into(), max_mb: 4_000, used_mb: None }];
        assert!(door_cannot_help(Some(2_000), &unread, 1_000, 2_000));
    }

    #[test]
    fn a_job_a_live_job_needs_is_needed_by_every_request() {
        let live = vec![parse_needs("fake PC disk\n\n  \n"), parse_needs("^other\r\n")];
        assert_eq!(live[0], vec!["fake PC disk".to_string()]);
        assert_eq!(live[1], vec!["other".to_string()]);
        assert!(is_needed("fake PC disk", &[], &live), "a live job's need protects from every asker");
        assert!(is_needed("vm", &["vm"], &[]), "the asker's own need");
        assert!(!is_needed("vm", &["disk"], &live), "nobody needs it");
        assert!(!is_needed("fake PC", &[], &live), "a name is matched whole, never by prefix");
    }

    #[test]
    fn processor_time_and_leases_are_read_by_file() {
        let t = "==> /sys/fs/cgroup/system.slice/a.scope/cpu.stat <==\nusage_usec 2500000\n\n==> /b/cpu.stat <==\nnope\n";
        assert_eq!(parse_cpu_blocks(t), vec![("/sys/fs/cgroup/system.slice/a.scope/cpu.stat".to_string(), 2_500)]);
        assert_eq!(wsl_unit_cpu_file("arch-apercu-hote.scope"), "/sys/fs/cgroup/system.slice/arch-apercu-hote.scope/cpu.stat");
        assert_eq!(parse_lease("5508\n"), Some(5_508));
        assert_eq!(parse_lease("x"), None);
    }

    #[test]
    fn backfill_can_be_turned_off_but_the_idle_stop_never() {
        let s = parse_settings("backfill no\n").unwrap();
        assert!(s.idle_stop && !s.backfill);
        assert!(parse_settings("idle-stop no\n").unwrap_err().contains("--needs"), "2026-12-20: never a machine-wide switch");
        let d = parse_settings("").unwrap();
        assert!(d.idle_stop && d.backfill);
        assert!(parse_settings("idle-stop maybe\n").is_err());
        assert!(parse_settings("backfill yes\nbackfill no\n").is_err());
    }

    #[test]
    fn a_long_wait_says_what_it_waits_for() {
        let r = admit(Some(5_000), &held3(), 3_000, 4_000).unwrap_err();
        let line = waiting_report("build", 4_000, 125, &r);
        assert!(line.starts_with("admit: build (4000 MB) has waited 2 min 5 s: memory left 5000 MB"), "{line}");
    }

    /// THE TRINITY, rule 3: every wait has a limit, set by the machine file and never 0; past it the waiter gives
    /// up and says so FIRST, before the numbers of the addition (who holds the room still named after them).
    #[test]
    fn a_wait_has_a_limit_and_the_waiter_gives_up_named() {
        assert_eq!(parse_settings("").unwrap().wait_limit_s, DEFAULT_WAIT_LIMIT_S);
        assert_eq!(parse_settings("wait-limit-s 30\n").unwrap().wait_limit_s, 30);
        assert!(parse_settings("wait-limit-s 0\n").unwrap_err().contains("endless"));
        assert!(parse_settings("wait-limit-s 30\nwait-limit-s 40\n").unwrap_err().contains("twice"));
        assert!(parse_settings("wait-report-s 5\nwait-limit-s 30\n").is_ok(), "two keys, two slots");
        assert_eq!(parse_settings("wait-report-s 5\n").unwrap().wait_limit_s, DEFAULT_WAIT_LIMIT_S, "report never sets the limit");
        assert!(!wait_over(30, 29_999));
        assert!(wait_over(30, 30_000));
        assert_eq!(until_limit_ms(30, 29_000), 1_000);
        assert_eq!(until_limit_ms(30, 31_000), 0);
        let mut r = admit(Some(5_000), &held3(), 3_000, 4_000).unwrap_err();
        assert_eq!(r.gave_up_after_s, None, "a refusal never says it gave up");
        r.gave_up_after_s = Some(600);
        assert!(r.to_string().starts_with("gave up after 600 s of waiting (wait-limit-s: never an endless wait): memory left 5000 MB"), "{r}");
    }

    #[test]
    fn an_automation_turned_on_by_name_is_on() {
        let s = parse_settings("backfill no\n").unwrap();
        assert!(!s.backfill);
        let s = parse_settings("idle-stop yes\nbackfill yes\n").unwrap();
        assert!(s.idle_stop && s.backfill, "yes is on, whatever the default");
    }

    /// The window starts at the first sample; a busy job starts a new one; an undecided job is looked at again when
    /// its window ends; a time that went back restarts the window.
    #[test]
    fn an_idle_job_is_judged_over_one_window_each_turn() {
        let first = idle_step(None, (1_000, 50), 10_000, 5);
        assert_eq!(first, IdleStep { idle: false, first: (1_000, 50), look_in_ms: Some(10_000) });
        let later = idle_step(Some((1_000, 50)), (4_000, 60), 10_000, 5);
        assert_eq!(later, IdleStep { idle: false, first: (1_000, 50), look_in_ms: Some(7_000) });
        assert_eq!(idle_step(Some((1_000, 50)), (11_000, 60), 10_000, 5), IdleStep { idle: true, first: (1_000, 50), look_in_ms: None });
        assert_eq!(idle_step(Some((1_000, 50)), (11_000, 9_050), 10_000, 5), IdleStep { idle: false, first: (11_000, 9_050), look_in_ms: Some(10_000) });
        assert_eq!(idle_step(Some((1_000, 50)), (4_000, 10), 10_000, 5).first, (4_000, 10), "time went back: new window");
        assert_eq!(idle_step(Some((1_000, 50)), (10_999, 50), 10_000, 5).look_in_ms, Some(1), "never a zero wait");
    }

    /// NOTHING HOLDS THE ROOM FOREVER (operator, 2026-12-20): an idle job or one held past `hold-limit-s` gives way
    /// to ANY waiting request, whatever its rank and WITHOUT its consent (no `yields`, no `idle_stop`); no job is
    /// spared by name, and a live job's need still protects it.
    #[test]
    fn nothing_holds_the_room_forever_without_its_consent() {
        let held = [Held { name: "server".into(), max_mb: 6_000, used_mb: Some(6_000) }];
        let stubborn = Rank { priority: 2, yields: false, idle_stop: false };
        let c = Candidate { held: 0, rank: stubborn, born: 1, idle: true, needed: false, own: false, overtime: false };
        assert_eq!(yield_plan(Some(1_000), &held, 500, 4_000, 0, &[c]), Some(vec![0]), "an idle job kept its room because it never opted in");
        let busy_overtime = Candidate { idle: false, overtime: true, ..c };
        assert_eq!(yield_plan(Some(1_000), &held, 500, 4_000, 0, &[busy_overtime]), Some(vec![0]), "a job held past the limit kept its room");
        assert_eq!(yield_plan(Some(1_000), &held, 500, 4_000, 0, &[Candidate { needed: true, ..busy_overtime }]), None, "a live job's need was overridden");
        assert_eq!(yield_plan(Some(1_000), &held, 500, 4_000, 0, &[Candidate { idle: false, ..c }]), None, "a busy job in time was stopped for nothing");
        // Order: idle first, then overtime, then the rank's own yield.
        let two = [Held { name: "a".into(), max_mb: 6_000, used_mb: Some(6_000) }, Held { name: "b".into(), max_mb: 6_000, used_mb: Some(6_000) }];
        let low = Candidate { held: 0, rank: Rank { priority: 0, yields: true, idle_stop: false }, born: 1, idle: false, needed: false, own: false, overtime: false };
        let over = Candidate { held: 1, overtime: true, rank: stubborn, ..low };
        assert_eq!(yield_plan(Some(1_000), &two, 500, 4_000, 1, &[low, over]), Some(vec![1]), "the overtime job goes before a job still in time");
    }

    #[test]
    fn the_hold_limit_lives_in_the_machine_file_and_no_job_is_spared_by_name() {
        assert_eq!(parse_settings("").unwrap().hold_limit_s, DEFAULT_HOLD_LIMIT_S);
        assert_eq!(parse_settings("hold-limit-s 120\n").unwrap().hold_limit_s, 120);
        assert!(parse_settings("hold-limit-s 0\n").unwrap_err().contains("every job"));
        assert!(parse_settings("hold-limit-s 5\nhold-limit-s 6\n").unwrap_err().contains("twice"));
        assert_eq!(parse_settings("wait-limit-s 30\n").unwrap().hold_limit_s, DEFAULT_HOLD_LIMIT_S, "two keys, two slots");
        // 🛑 NO EXEMPTION, EVER (operator, 2026-12-20): refused by name, whatever its form.
        for line in ["hold-exempt bench VM -- the operator's VM\n", "hold-exempt bench VM\n", "hold-exempt\n"] {
            assert!(parse_settings(line).unwrap_err().contains("ever spared by name"), "an exemption accepted: {line}");
        }
        assert!(parse_settings("idle-stop no\n").is_err(), "a machine-wide switch off");
        assert!(parse_settings("idle-stop yes\n").unwrap().idle_stop);
        assert!(!overtime(60, Some(59_999)) && overtime(60, Some(60_000)) && !overtime(60, None));
        assert_eq!(until_overtime(60, Some(59_000)), Some(1_000));
        assert_eq!(until_overtime(60, Some(60_000)), None);
        assert_eq!(until_overtime(60, None), None);
    }

    /// An asked job past its grace is stopped by the kernel, whatever it promised; a lease never (only its release
    /// command gives its memory back). `admit run` restarts only a job that promised `yields`.
    #[test]
    fn an_asked_job_is_stopped_past_its_grace_never_a_lease() {
        assert!(must_force(Some(61), 60, false));
        assert!(!must_force(Some(60), 60, false), "stopped before its grace ended");
        assert!(!must_force(None, 60, false), "stopped without being asked");
        assert!(!must_force(Some(999), 60, true), "a lease killed: its memory would stay held and uncounted");
        assert!(restarts_when_asked(true, false));
        assert!(!restarts_when_asked(false, false), "a job that never promised to restart was restarted");
        assert!(!restarts_when_asked(true, true));
    }

    /// One turn over one job: only a job THIS request asked, stopped once, woken for at the end of its grace;
    /// never a lease, never a job asked by someone else.
    #[test]
    fn a_job_is_stopped_once_only_by_the_request_that_asked_it() {
        assert_eq!(force_step(true, false, Some(61), 60, false), Force::Now);
        assert_eq!(force_step(true, true, Some(61), 60, false), Force::Nothing, "stopped twice: named twice, and its pid may be another job by now");
        assert_eq!(force_step(false, false, Some(61), 60, false), Force::Nothing, "stopped a job another request asked");
        assert_eq!(force_step(true, false, Some(20), 60, false), Force::In(41_000));
        assert_eq!(force_step(true, false, None, 60, false), Force::Nothing);
        assert_eq!(force_step(true, false, Some(999), 60, true), Force::Nothing, "a lease woke the wait for a stop that never comes");
    }

    #[test]
    fn an_unreadable_job_is_read_again_after_a_window() {
        assert_eq!(idle_look(None, 1_000), Some(1_000), "unreadable once = never judged again");
        assert_eq!(idle_look(None, 0), Some(1));
        let undecided = idle_step(None, (5_000, 10), 1_000, 2);
        assert_eq!(idle_look(Some(&undecided), 1_000), undecided.look_in_ms);
        let idle = idle_step(Some((0, 10)), (2_000, 10), 1_000, 2);
        assert!(idle.idle);
        assert_eq!(idle_look(Some(&idle), 1_000), None, "an idle job decided needs no more look");
    }

    /// 10 <- 5 <- 3 <- 1 (pid <- parent); 7 reused the pid of a dead parent after its child started.
    #[test]
    fn a_request_knows_its_true_ancestors_only() {
        let parent = |p: u32| match p {
            10 => Some(5),
            5 => Some(3),
            3 => Some(1),
            1 => Some(0),
            20 => Some(7),
            30 => Some(30),
            _ => None,
        };
        let start = |p: u32| match p {
            1 => Some(1),
            3 => Some(3),
            5 => Some(5),
            10 => Some(10),
            7 => Some(50),
            20 => Some(20),
            30 => Some(30),
            _ => None,
        };
        assert_eq!(ancestors(10, &parent, &start), vec![5, 3, 1]);
        assert_eq!(ancestors(20, &parent, &start), Vec::<u32>::new(), "a parent born after its child is not its parent");
        assert_eq!(ancestors(30, &parent, &start), Vec::<u32>::new(), "a process is never its own parent");
        assert_eq!(ancestors(99, &parent, &start), Vec::<u32>::new());
        let same = |p: u32| if p == 10 { Some(10) } else { Some(5) };
        assert_eq!(ancestors(10, &parent, &same), vec![5, 3, 1], "started in the same tick: still its parent");
        let looping = |p: u32| Some(if p == 2 { 4 } else { 2 });
        assert_eq!(ancestors(4, &looping, &|_| Some(0)), vec![2], "a loop ends");
    }

    #[test]
    fn a_claim_is_rewritten_only_when_it_changes() {
        assert!(claim_rewrite(None, false));
        assert!(claim_rewrite(None, true));
        assert!(!claim_rewrite(Some(true), true));
        assert!(!claim_rewrite(Some(false), false));
        assert!(claim_rewrite(Some(false), true));
        assert!(claim_rewrite(Some(true), false));
    }

    #[test]
    fn a_wait_report_comes_every_period_and_never_when_off() {
        assert!(!report_due(0, 10_000_000, 10_000_000), "0 = off");
        assert!(report_due(5, 5_000, 5_000));
        assert!(!report_due(5, 4_999, 5_000));
        assert!(!report_due(5, 5_000, 4_999), "never before it waited one period");
        assert!(!report_due(5, 1, 1));
    }

    #[test]
    fn only_memory_outside_the_door_is_rechecked_by_time() {
        assert!(waits_outside(Next::WaitForMemory, false));
        assert!(waits_outside(Next::Refuse, true));
        assert!(!waits_outside(Next::Refuse, false));
    }

    #[test]
    fn each_wsl_unit_gets_its_own_memory_and_processor_time() {
        let t = "==> /sys/fs/cgroup/system.slice/a.scope/memory.current <==\n2097152\n\
                 ==> /sys/fs/cgroup/system.slice/a.scope/cpu.stat <==\nusage_usec 3000000\n\
                 ==> /sys/fs/cgroup/system.slice/b.service/cpu.stat <==\nusage_usec 1000\n";
        assert_eq!(wsl_unit_reads(&["a.scope", "b", "c.scope"], t), vec![(Some(2), Some(3_000)), (None, Some(1)), (None, None)]);
        let reads = vec![(("arch".to_string(), "a.scope".to_string()), (Some(2), Some(3_000))), (("deb".to_string(), "a.scope".to_string()), (Some(9), None))];
        assert_eq!(unit_read(&reads, "deb", "a.scope"), (Some(9), None));
        assert_eq!(unit_read(&reads, "arch", "a.scope"), (Some(2), Some(3_000)));
        assert_eq!(unit_read(&reads, "arch", "b"), (None, None));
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
        let r = |priority, yields| Rank { priority, yields, idle_stop: false };
        // left 8 000; held: an old build 3 000 (used 1 000), a young build 3 000 (used 500), a render 2 000
        // (used 0, never yields), the floor 1 000.
        let held = [h("old build", 3_000, Some(1_000)), h("young build", 3_000, Some(500)), h("render", 2_000, Some(0))];
        let c = [
            Candidate { held: 0, rank: r(1, true), born: 10, idle: false, needed: false, own: false, overtime: false },
            Candidate { held: 1, rank: r(1, true), born: 20, idle: false, needed: false, own: false, overtime: false },
            Candidate { held: 2, rank: r(0, false), born: 5, idle: false, needed: false, own: false, overtime: false },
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
        let c2 = [Candidate { held: 0, rank: r(0, true), born: 1, idle: false, needed: false, own: false, overtime: false }, Candidate { held: 1, rank: r(1, true), born: 99, idle: false, needed: false, own: false, overtime: false }];
        assert_eq!(yield_plan(Some(8_000), &held, 1_000, 2_000, 2, &c2), Some(vec![0]));
    }

    #[test]
    fn a_waiting_claim_holds_its_room_against_less_important_requests_only() {
        let claims = [(5_000, 2, "ai answer".to_string()), (800, 1, "build".to_string())];
        let for_build = claims_above(1, &claims);
        assert_eq!(for_build, vec![h("ai answer (waiting, priority 2)", 5_000, Some(0))]);
        assert_eq!(claims_above(0, &claims).len(), 2);
        assert!(claims_above(2, &claims).is_empty());
        let line = claim_line(5_000, 2, "^ai\nanswer", false);
        assert_eq!(parse_claim_line(&line), Some((5_000, 2, "ai answer".into())));
        assert_eq!(parse_claim_line("5000 x"), None);
        assert_eq!(parse_claim_name("12-34.7.want"), Some((12, 34)));
        assert_eq!(parse_claim_name("12-34"), None);
        assert_eq!(parse_ledger_name("12-34.7.want"), None, "a claim is never read as a running job");
    }

    #[test]
    fn ledger_round_trip() {
        let rank = Rank { priority: 2, yields: true, idle_stop: false };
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
        let rank = Rank { priority: 1, yields: true, idle_stop: false };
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
        assert_eq!(claim_line(900, 2, "ai", false), "900 ^2n ai\n");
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
