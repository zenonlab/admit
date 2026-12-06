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
            Err(Refusal { left_mb, held_mb, want_mb, floor_mb, biggest: b })
        }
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
}

/// The floor when the machine file is absent: 3 GB for the human (enough for a desktop and a browser).
pub const DEFAULT_FLOOR_MB: u64 = 3072;

impl Default for Settings {
    fn default() -> Self {
        Settings { floor_mb: DEFAULT_FLOOR_MB, reserves: Vec::new() }
    }
}

/// Parses the machine file. Lines: `floor-mb <MB>` (once), `reserve <process name> <cap MB>` (any number),
/// `#` comments, blank lines. An unknown key, a repeated `floor-mb` or a bad number is a named refusal,
/// never a default (a typo would otherwise silently drop a reserve).
pub fn parse_settings(text: &str) -> Result<Settings, String> {
    let mut s = Settings::default();
    let mut floor_seen = false;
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
            ["reserve", name, v] => s.reserves.push(((*name).to_string(), num(v)?)),
            _ => return Err(format!("line {}: unknown or malformed « {line} » (keys: floor-mb <MB>, reserve <process> <MB>)", i + 1)),
        }
    }
    Ok(s)
}

/// One ledger entry: a running job's declared ceiling, the kernel object holding it (`key`: a Windows job
/// name, `-` when none) and its name. File name = `<pid>-<start>`, the process's identity (a pid alone is
/// reused).
pub fn ledger_line(max_mb: u64, beside_mb: u64, key: &str, name: &str) -> String {
    let key = if key.is_empty() { "-".to_string() } else { key.replace(char::is_whitespace, "_") };
    format!("{max_mb}+{beside_mb} {key} {}\n", name.replace(['\n', '\r'], " "))
}

/// A ledger entry read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub max_mb: u64,
    /// Memory the job takes OUTSIDE its process tree (a RAM disk it writes to): counted whole while it runs.
    pub beside_mb: u64,
    /// `None` when the job has no kernel object (no hard ceiling on this OS).
    pub key: Option<String>,
    pub name: String,
}

/// Reads a ledger entry back; `None` = torn or foreign (then the reader drops it).
pub fn parse_ledger_line(text: &str) -> Option<Entry> {
    let mut w = text.trim_end().splitn(3, ' ');
    let (max, beside) = w.next()?.split_once('+')?;
    let (max_mb, beside_mb) = (max.parse().ok()?, beside.parse().ok()?);
    let key = w.next()?;
    let name = w.next()?.to_string();
    Some(Entry { max_mb, beside_mb, key: (key != "-").then(|| key.to_string()), name })
}

/// `<pid>-<start>` of a ledger file name.
pub fn parse_ledger_name(file: &str) -> Option<(u32, u64)> {
    let (p, s) = file.split_once('-')?;
    Some((p.parse().ok()?, s.parse().ok()?))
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
    fn ledger_round_trip() {
        let e = parse_ledger_line(&ledger_line(2048, 300, "Global\\admit job", "coquille\nbuild")).unwrap();
        assert_eq!(e, Entry { max_mb: 2048, beside_mb: 300, key: Some("Global\\admit_job".into()), name: "coquille build".into() });
        assert_eq!(parse_ledger_line(&ledger_line(1, 0, "", "x")).unwrap().key, None);
        // A line without its beside part (torn, or written by a foreign format) is dropped, never half-read.
        assert_eq!(parse_ledger_line("12 - x"), None);
        assert_eq!(parse_ledger_line("x y z"), None);
        assert_eq!(parse_ledger_line("12 key"), None);
        assert_eq!(parse_ledger_name("1234-998877"), Some((1234, 998_877)));
        assert_eq!(parse_ledger_name("1234"), None);
    }
}
