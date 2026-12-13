//! The planner (DESIGN.md sections 3 to 7): pure decisions over boxes, curves, ranks and the machine's policy.
//! No I/O here: the sentinel measures, this module decides, the kernel enforces.
//! 🛑 NO PROGRAM NAME may ever appear in a decision: kinds come from the OS (foreground, service, VM, a job
//! started through admit), sizes and speeds from measurement. A list of names is wrong the day a new program
//! appears (DESIGN.md section 1).

/// A KIND of memory consumer: the unit of a box. Never a program.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The desktop shell and compositor (Windows `GetShellWindow`, Linux `session.slice`): its own box, so a
    /// full applications box never freezes the screen (DESIGN.md section 3, attack on the shell).
    Shell,
    /// What the human uses now (the foreground window and the session's applications).
    Interactive,
    /// A local AI's answer the human waits for.
    Ai,
    Build,
    Render,
    Vm,
    /// A RAM disk: counted at its cap, its memory belongs to a driver or a process, never to its writers.
    RamDisk,
    /// Work nobody waits for.
    Background,
}

pub const KINDS: [Kind; 8] = [Kind::Shell, Kind::Interactive, Kind::Ai, Kind::Build, Kind::Render, Kind::Vm, Kind::RamDisk, Kind::Background];

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Shell => "shell",
            Kind::Interactive => "interactive",
            Kind::Ai => "ai",
            Kind::Build => "build",
            Kind::Render => "render",
            Kind::Vm => "vm",
            Kind::RamDisk => "ramdisk",
            Kind::Background => "background",
        }
    }

    pub fn from_word(w: &str) -> Option<Kind> {
        KINDS.into_iter().find(|k| k.word() == w)
    }
}

/// The invariant of DESIGN.md section 3: every box cap together fits in RAM minus the system's reserve.
/// `Err(n)` = n MB too many. 🛑 RAM, never RAM + swap: past RAM the machine thrashes, a freeze in practice.
pub fn caps_fit(caps_mb: &[u64], ram_mb: u64, reserve_mb: u64) -> Result<(), u64> {
    let sum: u64 = caps_mb.iter().fold(0u64, |a, c| a.saturating_add(*c));
    let room = ram_mb.saturating_sub(reserve_mb);
    if sum <= room { Ok(()) } else { Err(sum - room) }
}

/// The system's reserve, measured: the peak of the system's own processes (services, kernel pools) plus a
/// quarter, never below `floor_mb`. A setting `reserve-system <MB>` replaces it.
pub fn system_reserve_mb(system_peak_mb: u64, floor_mb: u64) -> u64 {
    system_peak_mb.saturating_add(system_peak_mb / 4).max(floor_mb)
}

/// A job's learned curve: seconds it took at a given memory (MB). Points from real runs, any order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Curve {
    pub points: Vec<(u64, f64)>,
}

impl Curve {
    /// Time at `mb`, linear between measured points, flat past the ends (no guess beyond what was measured).
    /// `None` = nothing measured.
    pub fn time_at(&self, mb: u64) -> Option<f64> {
        let mut p = self.points.clone();
        p.sort_by_key(|x| x.0);
        let (first, last) = (*p.first()?, *p.last()?);
        if mb <= first.0 {
            return Some(first.1);
        }
        if mb >= last.0 {
            return Some(last.1);
        }
        let w = p.windows(2).find(|w| mb >= w[0].0 && mb <= w[1].0)?;
        let (a, b) = (w[0], w[1]);
        if b.0 == a.0 {
            return Some(a.1.min(b.1));
        }
        Some(a.1 + (b.1 - a.1) * (mb - a.0) as f64 / (b.0 - a.0) as f64)
    }

    /// Adds a measured run. Old points weigh less: a new point at the same memory (within 5 %) replaces the old
    /// one; a point slower than 3 times its neighbours' mean is an outlier (a loaded machine) and dropped.
    pub fn learn(&mut self, mb: u64, secs: f64) {
        if !(secs.is_finite() && secs > 0.0) {
            return;
        }
        if let Some(t) = self.time_at(mb) {
            if self.points.len() >= 2 && secs > 3.0 * t {
                return;
            }
        }
        self.points.retain(|(m, _)| m.abs_diff(mb) * 20 > mb.max(1));
        self.points.push((mb, secs));
        self.points.sort_by_key(|x| x.0);
        // Bounded: at most 16 points (a few bytes per job, forever).
        while self.points.len() > 16 {
            let i = self.points.len() / 2;
            self.points.remove(i);
        }
    }

    /// The memory to try next while the curve is young (fewer than 3 points): the unmeasured end first, then
    /// the middle; `None` = the curve is learned enough to be trusted.
    pub fn explore(&self, min_mb: u64, max_mb: u64) -> Option<u64> {
        if self.points.len() >= 3 || max_mb <= min_mb {
            return None;
        }
        let near = |m: u64| self.points.iter().any(|(p, _)| p.abs_diff(m) * 20 <= m.max(1));
        [max_mb, min_mb, (min_mb + max_mb) / 2].into_iter().find(|m| !near(*m))
    }

    /// The stored form: `mb:secs` pairs separated by spaces. Bad text = an empty curve, never a crash.
    pub fn to_line(&self) -> String {
        self.points.iter().map(|(m, s)| format!("{m}:{s:.3}")).collect::<Vec<_>>().join(" ")
    }

    pub fn from_line(line: &str) -> Curve {
        let points = line
            .split_whitespace()
            .filter_map(|p| {
                let (m, s) = p.split_once(':')?;
                let s: f64 = s.parse().ok()?;
                (s.is_finite() && s > 0.0).then_some((m.parse().ok()?, s))
            })
            .collect();
        Curve { points }
    }
}

/// One job asking for memory.
#[derive(Clone, Debug, PartialEq)]
pub struct Want {
    pub rank: u8,
    /// Seconds it has waited (aging: DESIGN.md section 5, nothing waits forever).
    pub waited_s: u64,
    /// The least it can run with (its smallest setting); the most that can help it.
    pub min_mb: u64,
    pub max_mb: u64,
    pub curve: Curve,
}

/// A rank raised by waiting: one rank per `aging_s` seconds waited (`aging_s` 0 = no aging).
pub fn effective_rank(rank: u8, waited_s: u64, aging_s: u64) -> f64 {
    rank as f64 + if aging_s == 0 { 0.0 } else { waited_s as f64 / aging_s as f64 }
}

/// Shares `free_mb` between jobs (DESIGN.md section 6). Each job first gets its minimum, the most important
/// first (a job whose minimum does not fit gets 0: it waits). Then each step of `step_mb` goes to the job that
/// gains the most seconds per GB, weighted by its effective rank, while that gain is at least `min_gain_s_per_gb`.
/// What nobody gains from stays free (file cache). A job without a curve stays at its minimum.
/// Complexity: O(steps × jobs), steps = free / step (4 096 for 1 TB in 256 MB steps).
pub fn allocate(free_mb: u64, wants: &[Want], step_mb: u64, min_gain_s_per_gb: f64, aging_s: u64) -> Vec<u64> {
    let step = step_mb.max(1);
    let weight: Vec<f64> = wants.iter().map(|w| 1.0 + effective_rank(w.rank, w.waited_s, aging_s)).collect();
    let mut order: Vec<usize> = (0..wants.len()).collect();
    order.sort_by(|a, b| weight[*b].total_cmp(&weight[*a]));
    let mut got = vec![0u64; wants.len()];
    let mut left = free_mb;
    for i in order {
        let m = wants[i].min_mb.min(wants[i].max_mb);
        if m <= left {
            got[i] = m;
            left -= m;
        }
    }
    loop {
        let mut best: Option<(usize, f64)> = None;
        for (i, w) in wants.iter().enumerate() {
            if got[i] == 0 && w.min_mb > 0 {
                continue; // waiting: its minimum did not fit
            }
            let next = (got[i] + step).min(w.max_mb);
            if next <= got[i] || next - got[i] > left {
                continue;
            }
            let (Some(now), Some(then)) = (w.curve.time_at(got[i]), w.curve.time_at(next)) else { continue };
            let per_gb = (now - then) * 1024.0 / (next - got[i]) as f64;
            if per_gb < min_gain_s_per_gb || per_gb <= 0.0 {
                continue;
            }
            let score = per_gb * weight[i];
            if best.is_none_or(|(_, s)| score > s) {
                best = Some((i, score));
            }
        }
        let Some((i, _)) = best else { break };
        let next = (got[i] + step).min(wants[i].max_mb);
        left -= next - got[i];
        got[i] = next;
    }
    got
}

/// A running job that could give its room back.
#[derive(Clone, Debug, PartialEq)]
pub struct Running {
    pub rank: u8,
    pub held_mb: u64,
    /// Seconds lost if it stops now (time run since its last point it can resume from).
    pub stop_cost_s: u64,
    /// It resumes or restarts by itself (a build, an AI model, a VM that saves its state).
    pub can_unload: bool,
}

/// Which jobs give way so `need_mb` fits for a job of rank `asker` (DESIGN.md section 5, step 3): only jobs
/// that can unload AND matter less; the least important first, then the one that loses the least, until the
/// room is there. `None` = even all of them would not make room: unload nobody (never a useless loss).
pub fn unload_choice(need_mb: u64, running: &[Running], asker: u8) -> Option<Vec<usize>> {
    if need_mb == 0 {
        return Some(Vec::new());
    }
    let mut c: Vec<usize> = (0..running.len()).filter(|i| running[*i].can_unload && running[*i].rank < asker).collect();
    c.sort_by_key(|i| (running[*i].rank, running[*i].stop_cost_s, std::cmp::Reverse(running[*i].held_mb)));
    let mut got = 0u64;
    let mut out = Vec::new();
    for i in c {
        out.push(i);
        got = got.saturating_add(running[i].held_mb);
        if got >= need_mb {
            return Some(out);
        }
    }
    None
}

/// Lending a box's GUARANTEED share (DESIGN.md section 6): only when the kernel can take it back in time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lend {
    Never,
    WithSwap,
    Always,
}

/// Whether a guaranteed share may be lent now. `kernel_reclaims` = the OS takes it back by itself (Linux
/// `memory.low` + oomd); `swap_mb` = the cushion that absorbs a reclaim. 🛑 Windows without swap: never,
/// whatever the setting says below `Always` (the borrower must be killed first: a reaction, too late).
pub fn lend_allowed(policy: Lend, swap_mb: u64, kernel_reclaims: bool) -> bool {
    match policy {
        Lend::Never => false,
        Lend::WithSwap => kernel_reclaims || swap_mb > 0,
        Lend::Always => true,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Desktop,
    Dev,
    Gamer,
    Laptop,
    Server,
    Ci,
    Small,
}

pub const PROFILES: [Profile; 7] = [Profile::Desktop, Profile::Dev, Profile::Gamer, Profile::Laptop, Profile::Server, Profile::Ci, Profile::Small];

impl Profile {
    pub fn word(self) -> &'static str {
        match self {
            Profile::Desktop => "desktop",
            Profile::Dev => "dev",
            Profile::Gamer => "gamer",
            Profile::Laptop => "laptop",
            Profile::Server => "server",
            Profile::Ci => "ci",
            Profile::Small => "small",
        }
    }
}

/// The profile a machine gets when its file names none: 6 GB or less = small; a battery = laptop; no desktop
/// session = server; else desktop.
pub fn detect_profile(ram_mb: u64, has_battery: bool, has_desktop: bool) -> Profile {
    if ram_mb <= 6 * 1024 {
        Profile::Small
    } else if has_battery {
        Profile::Laptop
    } else if !has_desktop {
        Profile::Server
    } else {
        Profile::Desktop
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Goal {
    Fastest,
    Quiet,
    Battery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnloadToDisk {
    Never,
    /// At most one unload per hour and `budget_mb` written per day.
    Rare,
    Always,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notify {
    Never,
    OnCut,
    Always,
}

/// The machine's policy: the profile's values, then each key of the file over them.
#[derive(Clone, Debug, PartialEq)]
pub struct Policy {
    pub profile: Profile,
    /// `None` = measured (`system_reserve_mb`).
    pub reserve_system_mb: Option<u64>,
    pub goal: Goal,
    /// Rank of each kind, in `KINDS` order.
    pub ranks: [u8; 8],
    pub min_gain_s_per_gb: f64,
    pub lend: Lend,
    pub unload_to_disk: UnloadToDisk,
    pub unload_budget_mb_per_day: u64,
    pub aging_s: u64,
    pub notify: Notify,
    /// The session (shell + interactive) keeps a guaranteed share; `false` on servers and CI.
    pub protect_session: bool,
    /// Background work paused (not only slowed) while a foreground program runs full screen.
    pub pause_background_on_foreground: bool,
    /// One heavy job at a time (small machines: no two jobs thrashing each other).
    pub one_heavy_at_a_time: bool,
    /// `(user, weight, guaranteed MB)`: the server profile's shares.
    pub users: Vec<(String, u32, u64)>,
    /// `cap <kind> <MB>`: room a box of that kind may still grow into, kept out of the applications box (a VM
    /// capped by its hypervisor, a RAM disk by its size; their present use is already in the measured system
    /// part). In `KINDS` order; `None` = 0.
    pub caps: [Option<u64>; 8],
    /// Seconds a job asked to give way has before the kernel stops it (it promised to yield and did not).
    pub yield_grace_s: u64,
}

impl Policy {
    pub fn of(profile: Profile) -> Policy {
        // shell, interactive, ai, build, render, vm, ramdisk, background
        let mut p = Policy {
            profile,
            reserve_system_mb: None,
            goal: Goal::Fastest,
            ranks: [9, 8, 7, 4, 3, 2, 5, 0],
            min_gain_s_per_gb: 1.0,
            lend: Lend::WithSwap,
            unload_to_disk: UnloadToDisk::Rare,
            unload_budget_mb_per_day: 16 * 1024,
            aging_s: 600,
            notify: Notify::OnCut,
            protect_session: true,
            pause_background_on_foreground: false,
            one_heavy_at_a_time: false,
            users: Vec::new(),
            caps: [None; 8],
            yield_grace_s: 60,
        };
        match profile {
            Profile::Desktop => {}
            Profile::Dev => {
                p.ranks = [9, 8, 7, 6, 3, 2, 5, 0];
                p.min_gain_s_per_gb = 0.5;
            }
            Profile::Gamer => {
                p.pause_background_on_foreground = true;
                p.min_gain_s_per_gb = 2.0;
            }
            Profile::Laptop => {
                p.goal = Goal::Battery;
                p.pause_background_on_foreground = true;
                p.min_gain_s_per_gb = 2.0;
                p.unload_to_disk = UnloadToDisk::Never;
            }
            Profile::Server => {
                p.protect_session = false;
                p.lend = Lend::WithSwap;
                p.notify = Notify::Never;
            }
            Profile::Ci => {
                p.protect_session = false;
                p.min_gain_s_per_gb = 0.0;
                p.notify = Notify::Never;
                p.aging_s = 0;
            }
            Profile::Small => {
                p.one_heavy_at_a_time = true;
                p.unload_to_disk = UnloadToDisk::Never;
            }
        }
        p
    }

    pub fn rank_of(&self, k: Kind) -> u8 {
        self.ranks[KINDS.iter().position(|x| *x == k).unwrap_or(0)]
    }

    pub fn cap_of(&self, k: Kind) -> u64 {
        self.caps[KINDS.iter().position(|x| *x == k).unwrap_or(0)].unwrap_or(0)
    }
}

/// The policy keys of the machine file (the same file as `floor-mb`; `parse_settings` hands these lines over).
/// `profile` is applied first wherever it is written; every other key overrides the profile. An unknown value,
/// a repeated key (except `priority` per kind and `user` per name) or a bad number is a named refusal.
pub fn parse_policy(lines: &[(usize, Vec<&str>)], detected: Profile) -> Result<Policy, String> {
    let mut profile = detected;
    let mut seen_profile = false;
    for (n, w) in lines {
        if w.first() == Some(&"profile") {
            if seen_profile {
                return Err(format!("line {n}: profile given twice"));
            }
            seen_profile = true;
            profile = match w.as_slice() {
                [_, v] => PROFILES.into_iter().find(|p| p.word() == *v).ok_or_else(|| {
                    format!("line {n}: profile « {v} » (one of: {})", PROFILES.map(|p| p.word()).join(", "))
                })?,
                _ => return Err(format!("line {n}: profile <name>")),
            };
        }
    }
    let mut p = Policy::of(profile);
    let mut seen: Vec<String> = Vec::new();
    for (n, w) in lines {
        let key = w[0];
        let once = match key {
            "priority" => format!("priority {}", w.get(1).unwrap_or(&"")),
            "user" => format!("user {}", w.get(1).unwrap_or(&"")),
            "cap" => format!("cap {}", w.get(1).unwrap_or(&"")),
            k => k.to_string(),
        };
        if key != "profile" {
            if seen.contains(&once) {
                return Err(format!("line {n}: {once} given twice"));
            }
            seen.push(once);
        }
        let num = |v: &str| v.parse::<u64>().map_err(|_| format!("line {n}: « {v} » is not a whole number"));
        let bad = |what: &str| Err(format!("line {n}: {key} {what}"));
        match (key, &w[1..]) {
            ("profile", _) => {}
            ("reserve-system", ["auto"]) => p.reserve_system_mb = None,
            ("reserve-system", [v]) => p.reserve_system_mb = Some(num(v)?),
            ("goal", [v]) => {
                p.goal = match *v {
                    "fastest" => Goal::Fastest,
                    "quiet" => Goal::Quiet,
                    "battery" => Goal::Battery,
                    _ => return bad("fastest|quiet|battery"),
                }
            }
            ("priority", [k, r]) => {
                let Some(i) = KINDS.iter().position(|x| x.word() == *k) else {
                    return bad(&format!("<kind> <rank>, kinds: {}", KINDS.map(|k| k.word()).join(", ")));
                };
                p.ranks[i] = u8::try_from(num(r)?).map_err(|_| format!("line {n}: rank 0 to 255"))?;
            }
            ("min-gain", [v]) => {
                p.min_gain_s_per_gb = v.parse::<f64>().ok().filter(|x| x.is_finite() && *x >= 0.0).ok_or(format!("line {n}: min-gain <seconds per GB>"))?
            }
            ("lend", [v]) => {
                p.lend = match *v {
                    "never" => Lend::Never,
                    "with-swap" => Lend::WithSwap,
                    "always" => Lend::Always,
                    _ => return bad("never|with-swap|always"),
                }
            }
            ("unload-to-disk", [m, rest @ ..]) if rest.len() <= 1 => {
                p.unload_to_disk = match *m {
                    "never" => UnloadToDisk::Never,
                    "rare" => UnloadToDisk::Rare,
                    "always" => UnloadToDisk::Always,
                    _ => return bad("never|rare|always [MB per day]"),
                };
                if let [b] = rest {
                    p.unload_budget_mb_per_day = num(b)?;
                }
            }
            ("aging", [v]) => p.aging_s = num(v)?,
            ("yield-grace", [v]) => p.yield_grace_s = num(v)?,
            ("notify", [v]) => {
                p.notify = match *v {
                    "never" => Notify::Never,
                    "on-cut" => Notify::OnCut,
                    "always" => Notify::Always,
                    _ => return bad("never|on-cut|always"),
                }
            }
            ("cap", [k, v]) => {
                let Some(i) = KINDS.iter().position(|x| x.word() == *k) else {
                    return bad(&format!("<kind> <MB>, kinds: {}", KINDS.map(|k| k.word()).join(", ")));
                };
                p.caps[i] = Some(num(v)?);
            }
            ("user", [u, wt, m]) => {
                let wt = u32::try_from(num(wt)?).map_err(|_| format!("line {n}: weight too big"))?;
                p.users.push(((*u).to_string(), wt, num(m)?));
            }
            _ => return Err(format!("line {n}: malformed « {} »", w.join(" "))),
        }
    }
    Ok(p)
}

/// The keys `parse_policy` owns (so `parse_settings` hands them over and refuses anything else).
pub const POLICY_KEYS: [&str; 12] = ["profile", "reserve-system", "goal", "priority", "min-gain", "lend", "unload-to-disk", "aging", "notify", "user", "cap", "yield-grace"];

/// A job asked to give way `asked_s` seconds ago and still running: past `grace_s` it broke its promise
/// (`yields`), and the kernel stops it (DESIGN.md section 8). Never before the grace, never a job not asked.
pub fn overdue(asked_s: Option<u64>, grace_s: u64) -> bool {
    asked_s.is_some_and(|a| a > grace_s)
}

/// The box caps of a machine (DESIGN.md section 3): the shell's measured need, the session's guaranteed share,
/// the VM and RAM disk at their caps, the rest to jobs. `Err(n)` = the fixed parts alone are n MB too many:
/// the machine file must shrink a cap (said by name, never silently squeezed).
pub fn box_caps(ram_mb: u64, reserve_mb: u64, shell_mb: u64, session_mb: u64, vm_mb: u64, ramdisk_mb: u64) -> Result<u64, u64> {
    let fixed = [shell_mb, session_mb, vm_mb, ramdisk_mb];
    caps_fit(&fixed, ram_mb, reserve_mb)?;
    Ok(ram_mb - reserve_mb - fixed.iter().sum::<u64>())
}

/// The caps of several boxes sharing ONE total (DESIGN.md section 3: on Windows a program already in a job of
/// its own can only join a box nested in that job, so the applications are held by one box per family).
/// Returns (cap, notify_at) per box. Any ONE family may take all the free room (`use + free`), never more: a
/// fixed share per family made a normal program fail with room left (34 families measured on one desktop).
/// `notify_at` = use + half the free room: the kernel warns the sentinel there and the room is split again, so
/// a runaway program halves the room at each warning and is stopped when none is left. Boxes holding more
/// than the total keep what they hold (never capped under use).
pub fn split_caps(total: u64, uses: &[u64]) -> Vec<(u64, u64)> {
    let free = total.saturating_sub(uses.iter().sum());
    uses.iter().map(|&u| (u + free, u + free / 2)).collect()
}

/// What the applications box takes (DESIGN.md section 3): the shell's descendants, AND every other process
/// whose program is not one of the operating system's own (`os_own`: its image lives in the OS's directory,
/// asked of the OS, never a list of names; unknown = the OS's, outside, the safe side for typing). Attack
/// measured on a real desktop: the terminal, the AI client and the browser were NOT the shell's descendants
/// (started by a system broker, or their parent had exited) and the box held 279 MB of ~8 GB of applications.
/// The shell itself is never boxed. Only processes of the same user are boxed (checked by the caller).
pub fn boxed(procs: &[(u32, u32, u64)], root: u32, os_own: impl Fn(u32) -> bool) -> Vec<u32> {
    let mut out = descendants(procs, root);
    for &(pid, _, _) in procs {
        if pid != root && pid != 0 && !out.contains(&pid) && !os_own(pid) {
            out.push(pid);
        }
    }
    // What a boxed program started is boxed too (a command shell in a terminal), as the kernel does for every
    // birth after adoption. A child started before its parent is a reused pid, never a child. Bounded passes:
    // N processes x 64 levels (a few hundred processes on a desktop).
    let born = |pid: u32| procs.iter().find(|p| p.0 == pid).map_or(u64::MAX, |p| p.2);
    for _ in 0..64 {
        let before = out.len();
        for &(pid, parent, start) in procs {
            if pid != root && parent != pid && !out.contains(&pid) && out.contains(&parent) && born(parent) <= start {
                out.push(pid);
            }
        }
        if out.len() == before {
            break;
        }
    }
    out
}

/// The processes descending from `root` (the desktop shell): what the user started. Attack (DESIGN.md section 3):
/// boxing the whole session also boxed Windows' own pieces running as the user (keyboard input, start menu),
/// started by services, never by the shell; a full box could then freeze typing. `procs` = (pid, parent pid,
/// start time); a parent that started AFTER its child is a reused pid, never an ancestor. Depth bounded.
pub fn descendants(procs: &[(u32, u32, u64)], root: u32) -> Vec<u32> {
    let at = |pid: u32| procs.iter().find(|p| p.0 == pid);
    let mut out = Vec::new();
    for &(pid, _, _) in procs {
        let mut cur = pid;
        for _ in 0..64 {
            let Some(&(_, parent, born)) = at(cur) else { break };
            if parent == root && at(root).is_none_or(|r| r.2 <= born) {
                out.push(pid);
                break;
            }
            match at(parent) {
                Some(&(_, _, pborn)) if pborn <= born && parent != cur => cur = parent,
                _ => break,
            }
        }
    }
    out
}

/// The ceiling a learned job gets when memory can buy it speed (DESIGN.md section 6): never below `base` (its
/// measured need), at most `top`. A young curve explores (the unmeasured end first); a learned one gets what
/// `allocate` gives it alone against `room`. A job whose time does not move with memory stays at `base`.
pub fn sized_for_speed(base: u64, top: u64, room: u64, curve: &Curve, rank: u8, min_gain_s_per_gb: f64) -> u64 {
    let top = top.min(room).max(base);
    if top <= base {
        return base;
    }
    if let Some(m) = curve.explore(base, top) {
        return m;
    }
    let w = Want { rank, waited_s: 0, min_mb: base, max_mb: top, curve: curve.clone() };
    allocate(room, &[w], 256, min_gain_s_per_gb, 0)[0].max(base)
}

/// The cap actually set on a box that already holds `using_mb` (attack, DESIGN.md section 3: a sentinel starting
/// on a session already bigger than its planned share would make EVERY program of it fail at once). Never below
/// what it holds plus `floor_mb` of room. `true` = the planned cap was raised: the invariant does not hold right
/// now, said by the caller, and the box shrinks back as the session gives memory back (re-planned at each event).
pub fn safe_cap(planned_mb: u64, using_mb: u64, floor_mb: u64) -> (u64, bool) {
    let least = using_mb.saturating_add(floor_mb);
    if planned_mb >= least { (planned_mb, false) } else { (least, true) }
}

#[cfg(test)]
mod plan_tests {
    use super::*;

    fn curve(p: &[(u64, f64)]) -> Curve {
        Curve { points: p.to_vec() }
    }

    /// machine.conf names kinds by word (`cap vm 4096`): a word read as another kind caps the wrong programs.
    #[test]
    fn every_kind_is_read_back_from_its_own_word_only() {
        for k in KINDS {
            assert_eq!(Kind::from_word(k.word()), Some(k), "{}", k.word());
        }
        assert_eq!(Kind::from_word("nothing"), None);
    }

    #[test]
    fn the_sum_of_caps_never_passes_ram_minus_the_reserve() {
        assert_eq!(caps_fit(&[4000, 10240, 12288], 32768, 4096), Ok(()));
        assert_eq!(caps_fit(&[4000, 10240, 12288, 3000], 32768, 4096), Err(856));
        assert_eq!(caps_fit(&[u64::MAX, 1], 1, 0), Err(u64::MAX - 1), "never wraps");
        // Attack of the RAM disk and the VM (DESIGN.md 3): counted at their caps, the jobs get what is left.
        assert_eq!(box_caps(32768, 4096, 512, 6144, 10240, 12288), Err(512));
        assert_eq!(box_caps(32768, 4096, 512, 6144, 4096, 8192), Ok(9728));
        assert_eq!(system_reserve_mb(2000, 1024), 2500);
        assert_eq!(system_reserve_mb(100, 1024), 1024);
    }

    #[test]
    fn only_what_the_shell_started_is_boxed_never_the_systems_own_pieces() {
        // 10 = shell, 20 = terminal (by the shell), 30 = editor (by the terminal), 40 = input service (by 5, a
        // service), 50 = a pid reused: its "parent" 30 started after it.
        let p = [(10, 1, 100), (20, 10, 110), (30, 20, 120), (40, 5, 90), (5, 1, 10), (50, 30, 115), (60, 60, 130)];
        let mut d = descendants(&p, 10);
        d.sort();
        assert_eq!(d, vec![20, 30]);
        assert!(descendants(&p, 99).is_empty());
    }

    #[test]
    fn an_application_not_started_by_the_shell_is_boxed_the_systems_pieces_never() {
        // 10 = shell; 20 = terminal started by a system broker (5); 30 = browser whose parent exited (77);
        // 40 = input service (the OS's own program, started by 5); 50 = a command shell (the OS's program)
        // started by the shell: a descendant, boxed.
        // 60 = a command shell (the OS's program) started by the terminal: boxed with it; 70 = an OS program whose
        // "parent" 20 started after it: a reused pid, outside.
        let p = [(10, 1, 100), (5, 1, 10), (20, 5, 110), (30, 77, 120), (40, 5, 90), (50, 10, 130), (60, 20, 140), (70, 20, 105)];
        let os = |pid: u32| matches!(pid, 1 | 5 | 10 | 40 | 50 | 60 | 70);
        let mut b = boxed(&p, 10, os);
        b.sort();
        assert_eq!(b, vec![20, 30, 50, 60]);
        assert!(!boxed(&p, 10, |_| true).contains(&40), "unknown = the OS's own: never boxed");
    }

    #[test]
    fn boxes_of_several_families_share_one_total_and_any_one_may_take_the_free_room() {
        assert_eq!(split_caps(1000, &[100, 200, 100]), vec![(700, 400), (800, 500), (700, 400)]);
        assert_eq!(split_caps(1000, &[700, 600]), vec![(700, 700), (600, 600)], "over the total: never under use");
        assert!(split_caps(1000, &[]).is_empty());
        for t in [0u64, 1, 7, 999, 1001] {
            let uses = [3u64, 5, 11];
            for (c, u) in split_caps(t, &uses).iter().zip(uses) {
                assert!(c.0 >= u && c.1 >= u && c.1 <= c.0, "{t} {c:?}");
                assert!(c.0 <= t.max(19) - (19 - u).min(t.max(19)), "one family never passes the total: {t} {c:?}");
            }
        }
    }

    #[test]
    fn a_job_that_promised_to_yield_and_did_not_is_stopped_after_its_grace() {
        assert!(!overdue(None, 60), "never asked");
        assert!(!overdue(Some(60), 60), "within its grace");
        assert!(overdue(Some(61), 60));
        let l = |t: &'static str| -> Vec<(usize, Vec<&'static str>)> { t.lines().enumerate().map(|(i, x)| (i + 1, x.split_whitespace().collect())).collect() };
        assert_eq!(parse_policy(&l("yield-grace 5"), Profile::Desktop).unwrap().yield_grace_s, 5);
        assert_eq!(Policy::of(Profile::Desktop).yield_grace_s, 60);
    }

    #[test]
    fn a_learned_job_gets_the_memory_that_makes_it_faster_and_no_more() {
        let young = Curve::default();
        assert_eq!(sized_for_speed(1000, 4000, 9000, &young, 1, 1.0), 4000, "explore the big end first");
        assert_eq!(sized_for_speed(1000, 4000, 2000, &young, 1, 1.0), 2000, "never past the room");
        assert_eq!(sized_for_speed(1000, 4000, 500, &young, 1, 1.0), 1000, "never under its need");
        let fast = curve(&[(1000, 100.0), (2500, 40.0), (4000, 39.0)]);
        let got = sized_for_speed(1000, 4000, 9000, &fast, 1, 1.0);
        assert!((2500..4000).contains(&got), "{got}");
        let flat = curve(&[(1000, 50.0), (2500, 50.0), (4000, 50.0)]);
        assert_eq!(sized_for_speed(1000, 4000, 9000, &flat, 1, 1.0), 1000, "memory that buys nothing is not taken");
    }

    #[test]
    fn a_box_is_never_capped_under_what_it_already_holds() {
        assert_eq!(safe_cap(14000, 8000, 1024), (14000, false));
        assert_eq!(safe_cap(14000, 13500, 1024), (14524, true), "every program would fail at once");
        assert_eq!(safe_cap(0, u64::MAX, 1), (u64::MAX, true), "never wraps");
    }

    #[test]
    fn a_curve_reads_between_measures_and_never_guesses_past_them() {
        let c = curve(&[(4096, 90.0), (8192, 40.0), (16384, 38.0)]);
        assert_eq!(c.time_at(2048), Some(90.0));
        assert_eq!(c.time_at(6144), Some(65.0));
        assert_eq!(c.time_at(32768), Some(38.0));
        assert_eq!(Curve::default().time_at(1), None);
        let mut l = c.clone();
        l.learn(8300, 41.0);
        assert_eq!(l.points.len(), 3, "a point at the same memory replaces the old one");
        l.learn(8192, 500.0);
        assert!(l.points.iter().all(|p| p.1 < 100.0), "an outlier from a loaded machine is dropped");
        assert_eq!(Curve::from_line(&c.to_line()), c);
        assert_eq!(Curve::from_line("x y:z 5:-1 7:NaN"), Curve::default());
        assert_eq!(Curve::default().explore(1000, 4000), Some(4000));
        assert_eq!(curve(&[(4000, 9.0)]).explore(1000, 4000), Some(1000));
        assert_eq!(c.explore(1000, 4000), None);
        let mut big = Curve::default();
        for i in 1..40 {
            big.learn(i * 1000, 10.0);
        }
        assert!(big.points.len() <= 16, "bounded");
    }

    #[test]
    fn free_memory_goes_where_it_buys_the_most_time_and_nowhere_it_buys_none() {
        let build = Want { rank: 4, waited_s: 0, min_mb: 2048, max_mb: 16384, curve: curve(&[(2048, 200.0), (8192, 40.0), (16384, 38.0)]) };
        let render = Want { rank: 3, waited_s: 0, min_mb: 1024, max_mb: 8192, curve: curve(&[(1024, 100.0), (8192, 95.0)]) };
        let got = allocate(20000, &[build.clone(), render.clone()], 256, 1.0, 600);
        assert!(got[0] >= 8192, "the build gains a lot up to 8 GB: {got:?}");
        assert!(got[0] < 16384, "past 8 GB it gains almost nothing: left to the cache: {got:?}");
        assert!(got[1] < 4096, "the render gains little per GB: {got:?}");
        // Little memory: everything still runs, at its minimum.
        assert_eq!(allocate(3072, &[build.clone(), render.clone()], 256, 1.0, 600), vec![2048, 1024]);
        // Too little for both: the more important one runs, the other waits (0), never both thrashing.
        let two = allocate(2500, &[build.clone(), render.clone()], 256, 1.0, 600);
        assert!(two[0] >= 2048 && two[1] == 0, "the important one runs (and takes the leftover it gains from), the other waits: {two:?}");
        // Aging: the render that waited long enough passes first.
        let old = Want { waited_s: 6000, ..render.clone() };
        assert_eq!(allocate(2500, &[build.clone(), old], 256, 1.0, 600), vec![0, 1024]);
        // No curve: its minimum only.
        let blind = Want { curve: Curve::default(), ..build };
        assert_eq!(allocate(20000, &[blind], 256, 1.0, 600), vec![2048]);
    }

    #[test]
    fn room_is_taken_from_the_least_important_that_loses_the_least_or_from_nobody() {
        let r = |rank, held_mb, stop_cost_s, can_unload| Running { rank, held_mb, stop_cost_s, can_unload };
        let run = [r(0, 3000, 500, true), r(0, 3000, 5, true), r(1, 4000, 1, true), r(5, 9000, 0, true), r(0, 9000, 0, false)];
        assert_eq!(unload_choice(2000, &run, 4), Some(vec![1]), "the cheaper of the least important");
        assert_eq!(unload_choice(5000, &run, 4), Some(vec![1, 0]));
        assert_eq!(unload_choice(9000, &run, 4), Some(vec![1, 0, 2]));
        assert_eq!(unload_choice(20000, &run, 4), None, "never a useless loss");
        assert_eq!(unload_choice(1, &run, 0), None, "nobody matters less than rank 0");
        assert_eq!(unload_choice(0, &run, 0), Some(vec![]));
    }

    #[test]
    fn a_guaranteed_share_is_lent_only_when_the_kernel_can_take_it_back() {
        assert!(!lend_allowed(Lend::WithSwap, 0, false), "Windows without swap: never");
        assert!(lend_allowed(Lend::WithSwap, 4096, false));
        assert!(lend_allowed(Lend::WithSwap, 0, true), "Linux memory.low");
        assert!(!lend_allowed(Lend::Never, 4096, true));
        assert!(lend_allowed(Lend::Always, 0, false));
    }

    #[test]
    fn profiles_are_detected_and_every_key_overrides_them_by_name_only() {
        assert_eq!(detect_profile(6144, false, true), Profile::Small);
        assert_eq!(detect_profile(16384, true, true), Profile::Laptop);
        assert_eq!(detect_profile(65536, false, false), Profile::Server);
        assert_eq!(detect_profile(32768, false, true), Profile::Desktop);
        let l = |t: &'static str| -> Vec<(usize, Vec<&'static str>)> { t.lines().enumerate().map(|(i, x)| (i + 1, x.split_whitespace().collect())).collect() };
        let p = parse_policy(&l("lend never\nprofile small\npriority build 9\nunload-to-disk rare 4096\nuser ci 2 8192"), Profile::Desktop).unwrap();
        assert_eq!(p.profile, Profile::Small, "profile first wherever it is written");
        assert!(p.one_heavy_at_a_time);
        assert_eq!((p.lend, p.rank_of(Kind::Build), p.unload_to_disk, p.unload_budget_mb_per_day), (Lend::Never, 9, UnloadToDisk::Rare, 4096));
        assert_eq!(p.users, vec![("ci".to_string(), 2, 8192)]);
        let c = parse_policy(&l("cap vm 4096\ncap ramdisk 2048"), Profile::Desktop).unwrap();
        assert_eq!((c.cap_of(Kind::Vm), c.cap_of(Kind::RamDisk), c.cap_of(Kind::Build)), (4096, 2048, 0));
        assert!(parse_policy(&l("cap vm 1\ncap vm 2"), Profile::Desktop).is_err());
        assert!(parse_policy(&l("cap qemu 1"), Profile::Desktop).is_err(), "a kind, never a program");
        assert_eq!(parse_policy(&[], Profile::Gamer).unwrap(), Policy::of(Profile::Gamer));
        for bad in ["profile huge", "profile dev\nprofile ci", "goal slow", "priority firefox 3", "priority build 300", "lend maybe", "aging x", "min-gain -1", "goal fastest\ngoal quiet", "notify", "unload-to-disk rare 1 2"] {
            assert!(parse_policy(&l(bad), Profile::Desktop).is_err(), "{bad}");
        }
        assert!(parse_policy(&l("priority build 3\npriority render 2"), Profile::Desktop).is_ok(), "one priority per kind");
    }
}
