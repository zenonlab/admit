//! What the door reads of a WSL machine, and the memory it still holds although its Linux has already FREED it: room
//! for a job that runs INSIDE it.
//!
//! 🛑 Paid on 2026-12-23 (arch-config pass 1797986914): a build ended, its Linux freed gigabytes, and the bench VM,
//! which runs in that same Linux, waited 49 s at the door for Windows to see them. Linux hands freed pages back in
//! passes 2 s apart, about a sixteenth of each free list per pass (`mm/page_reporting.c`: « about 30 seconds » on an
//! idle system): « memory left » lags behind the truth, and only a job outside WSL has to wait for it.

/// What Linux is asked, by `head -v -n 1`: the first line of each is the number needed (`MemTotal`, `nr_free_pages`).
pub const GUEST_FILES: [&str; 2] = ["/proc/meminfo", "/proc/vmstat"];

/// (total, free) MB of the guest, from `head -v -n 1` on `GUEST_FILES`. Any other shape = `None` (no credit). WSL
/// kernels use 4 KiB pages.
pub fn guest_memory(text: &str) -> Option<(u64, u64)> {
    let number = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse::<u64>().ok());
    Some((number("MemTotal:")? / 1024, number("nr_free_pages ")? / 256))
}

/// Is `distro` up, from the answer of `wsl.exe --list --running --quiet` (one name a line, UTF-16 read as bytes, or a
/// sentence when none is up)? 🛑 Asked before ANY question to a distribution: `wsl.exe -d <distro>` STARTS a stopped one.
/// Paid on 2026-12-28: a WSL shut down to make room was woken by the very request it made room for, 1.2 GB lost.
pub fn is_up(running: &[u8], distro: &str) -> bool {
    let text: Vec<u8> = running.iter().copied().filter(|b| *b != 0).collect();
    String::from_utf8_lossy(&text).lines().any(|l| l.trim().eq_ignore_ascii_case(distro))
}

/// The words that ask `distro` to run `program` as root, and nothing at all when it is not up: naming it starts it.
pub fn question<'a>(running: &[u8], distro: &'a str, program: &[&'a str]) -> Option<Vec<&'a str>> {
    is_up(running, distro).then(|| [&["-d", distro, "-u", "root", "-e"], program].concat())
}

/// « Memory left » for a job that runs inside WSL: `left`, plus what the WSL machine holds (`host_mb`, its commit on
/// Windows) beyond what its Linux uses. ⚠️ Three bounds, each the safe direction: never more than Linux says is free,
/// never more than the job asks, never more than HALF the floor (a wrong reading then still leaves the other half).
/// 🛑 `left` MUST be read before the two others: a page handed back in between then counts once, never twice.
pub fn left_inside(left_mb: u64, host_mb: Option<u64>, guest: Option<(u64, u64)>, asks_mb: u64, floor_mb: u64) -> u64 {
    let (Some(host), Some((total, free))) = (host_mb, guest) else { return left_mb };
    let held_free = host.saturating_sub(total.saturating_sub(free)).min(free);
    left_mb.saturating_add(held_free.min(asks_mb).min(floor_mb / 2))
}

/// The name systemd knows a declared unit by (`wsl_unit_cgroup_file` says why).
pub fn unit_name(unit: &str) -> String {
    if unit.ends_with(".scope") || unit.ends_with(".service") { unit.to_string() } else { format!("{unit}.service") }
}

/// The unit's cgroup file read in the distribution (cgroup v2, systemd's system slice). A name ending in
/// `.scope` or `.service` is taken as is, any other gets `.service`. ⚠️ A program `wsl.exe` starts from Windows
/// lives OUTSIDE every unit (cgroup `/non-systemd`, measured 08/12/2026: QEMU 1.3 GB there, its service 2 MB):
/// the caller runs it in a scope (`systemd-run --scope --unit=<name>`) and names `<name>.scope`.
pub fn wsl_unit_cgroup_file(unit: &str) -> String {
    format!("/sys/fs/cgroup/system.slice/{}/memory.current", unit_name(unit))
}

/// `memory.current` (bytes) to MB, rounded UP (the safe direction: more used = less « may still take » is
/// wrong only if rounded down). Anything but one integer = `None` (the job is then counted whole).
pub fn cgroup_bytes_to_mb(text: &str) -> Option<u64> {
    let b: u64 = text.trim().parse().ok()?;
    Some(b.div_ceil(1024 * 1024))
}

/// The unit's own limit, `max` when it has none.
pub fn wsl_unit_max_file(unit: &str) -> String {
    wsl_unit_cgroup_file(unit).replace("/memory.current", "/memory.max")
}

/// (used, limit) MB of `unit`, from `head -v -n 1` on its two files. A unit WITHOUT a limit = `None`: its owner gave it
/// none, and one is never set on it from here.
pub fn unit_under_limit(unit: &str, text: &str) -> Option<(u64, u64)> {
    let blocks = crate::parse_head_blocks(text);
    let of = |file: String| blocks.iter().find(|(f, _)| *f == file).map(|(_, mb)| *mb);
    Some((of(wsl_unit_cgroup_file(unit))?, of(wsl_unit_max_file(unit))?))
}

/// Is `unit` held to exactly `to_mb`, as the kernel answers? `None` = unreadable, or no limit at all.
pub fn unit_limited_to(unit: &str, text: &str, to_mb: u64) -> Option<bool> {
    unit_under_limit(unit, text).map(|(_, max)| max == to_mb)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unit_is_raised_only_when_it_already_has_a_limit() {
        let answer = |max: &str| format!("==> /sys/fs/cgroup/system.slice/b.scope/memory.current <==\n3145728\n\n==> /sys/fs/cgroup/system.slice/b.scope/memory.max <==\n{max}\n");
        assert_eq!(unit_under_limit("b.scope", &answer("8388608")), Some((3, 8)));
        assert_eq!(unit_under_limit("b.scope", &answer("max")), None);
        assert_eq!(unit_under_limit("other", &answer("8388608")), None);
        assert_eq!((unit_limited_to("b.scope", &answer("8388608"), 8), unit_limited_to("b.scope", &answer("8388608"), 9)), (Some(true), Some(false)));
        assert_eq!(unit_limited_to("b.scope", &answer("max"), 8), None);
        assert_eq!((unit_name("b.scope"), unit_name("c.service"), unit_name("d")), ("b.scope".into(), "c.service".into(), "d.service".into()));
    }

    #[test]
    fn the_guests_memory_is_read_by_name_and_any_other_shape_gives_none() {
        let t = "==> /proc/meminfo <==\nMemTotal:       12252204 kB\n\n==> /proc/vmstat <==\nnr_free_pages 2042612\n";
        assert_eq!(guest_memory(t), Some((11965, 7978)));
        for bad in ["", "MemTotal: 12252204 kB\n", "nr_free_pages 5\n", "MemTotal: x kB\nnr_free_pages 5\n"] {
            assert_eq!(guest_memory(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_stopped_distribution_is_never_named() {
        assert_eq!(question(b"other\n", "archlinux", &["head"]), None);
        let asked = question(b"archlinux\n", "archlinux", &["head", "-v"]);
        assert_eq!(asked, Some(vec!["-d", "archlinux", "-u", "root", "-e", "head", "-v"]));
    }

    #[test]
    fn only_a_distribution_named_whole_on_a_line_is_up() {
        let utf16 = |t: &str| t.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        assert!(is_up(&utf16("Ubuntu\r\narchlinux\r\n"), "archlinux"));
        assert!(is_up(b"archlinux\n", "ArchLinux"), "WSL answers in UTF-8 when asked, and ignores the case of a name");
        assert!(is_up(&utf16("\u{5f20}\r\narchlinux\r\n"), "archlinux"), "a neighbour's name in another script hides nobody");
        for down in ["", "Ubuntu\r\n", "archlinux-trial\r\n", "There are no running distributions.\r\n"] {
            assert!(!is_up(&utf16(down), "archlinux"), "{down:?}");
        }
    }

    #[test]
    fn memory_linux_freed_counts_for_a_job_inside_it() {
        // The WSL machine holds 5000, its Linux uses 12000 - 8500 = 3500: 1500 are free in there already.
        assert_eq!(left_inside(4200, Some(5000), Some((12000, 8500)), 2600, 3072), 5700);
        // Everything handed back already: nothing to add.
        assert_eq!(left_inside(5700, Some(3500), Some((12000, 8500)), 2600, 3072), 5700);
        // Unreadable, on either side: the memory left as Windows says it.
        assert_eq!(left_inside(4200, None, Some((12000, 8500)), 2600, 3072), 4200);
        assert_eq!(left_inside(4200, Some(5000), None, 2600, 3072), 4200);
    }

    #[test]
    fn the_credit_never_passes_its_bounds() {
        let steps = [0u64, 1, 700, 1536, 3072, 9000, u64::MAX];
        for left in steps {
            for host in steps {
                for total in steps {
                    for free in steps {
                        for asks in steps {
                            for floor in steps {
                                let got = left_inside(left, Some(host), Some((total, free)), asks, floor);
                                assert!(got >= left);
                                let credit = got - left;
                                assert!(credit <= asks && credit <= floor / 2 && credit <= free && credit <= host);
                            }
                        }
                    }
                }
            }
        }
    }
}
