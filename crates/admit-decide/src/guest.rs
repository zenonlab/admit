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

/// « Memory left » for a job that runs inside WSL: `left`, plus what the WSL machine holds (`host_mb`, its commit on
/// Windows) beyond what its Linux uses. ⚠️ Three bounds, each the safe direction: never more than Linux says is free,
/// never more than the job asks, never more than HALF the floor (a wrong reading then still leaves the other half).
/// 🛑 `left` MUST be read before the two others: a page handed back in between then counts once, never twice.
pub fn left_inside(left_mb: u64, host_mb: Option<u64>, guest: Option<(u64, u64)>, asks_mb: u64, floor_mb: u64) -> u64 {
    let (Some(host), Some((total, free))) = (host_mb, guest) else { return left_mb };
    let held_free = host.saturating_sub(total.saturating_sub(free)).min(free);
    left_mb.saturating_add(held_free.min(asks_mb).min(floor_mb / 2))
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
    fn the_guests_memory_is_read_by_name_and_any_other_shape_gives_none() {
        let t = "==> /proc/meminfo <==\nMemTotal:       12252204 kB\n\n==> /proc/vmstat <==\nnr_free_pages 2042612\n";
        assert_eq!(guest_memory(t), Some((11965, 7978)));
        for bad in ["", "MemTotal: 12252204 kB\n", "nr_free_pages 5\n", "MemTotal: x kB\nnr_free_pages 5\n"] {
            assert_eq!(guest_memory(bad), None, "{bad:?}");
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
