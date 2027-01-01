//! « Memory left » of a Linux machine, from the text of `/proc/meminfo`.
//!
//! 🛑 What sits in the swap is still OWED: its programs take it back the moment they run, in RAM. `MemAvailable` alone
//! forgets it, so a full swap made the machine look roomy. Paid on 2027-01-01: 14 382 MB « available » with 8 191 of
//! 8 191 MB of compressed swap in use, a large job admitted, the machine frozen (the link is likely, not proven).
//! ⚠️ NEVER count the swap's free part as room: the door exists so that no job needs it. A machine without swap reads
//! exactly as before, and Windows never comes here (its commit counts every page, wherever it sits).

/// MB a new job may count on: available RAM, less what the swap holds. `strict` (overcommit mode 2): the commit limit
/// is a wall too, the lower decides. `None` = unreadable.
pub fn left_mb(meminfo: &str, strict: bool) -> Option<u64> {
    let kb = |k: &str| meminfo.lines().find_map(|l| l.strip_prefix(k)?.split_whitespace().next()?.parse::<u64>().ok());
    let of = |k: &str| kb(k).unwrap_or(0);
    let owed = of("SwapTotal:").saturating_sub(of("SwapFree:")).saturating_sub(of("SwapCached:"));
    let left = kb("MemAvailable:")?.saturating_sub(owed);
    let commit = match (strict, kb("CommitLimit:"), kb("Committed_AS:")) {
        (true, Some(limit), Some(used)) => limit.saturating_sub(used),
        _ => u64::MAX,
    };
    Some(left.min(commit) / 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(available: u64, cached: u64, total: u64, free: u64) -> String {
        let kb = |mb: u64| mb * 1024;
        format!(
            "MemTotal:       {} kB\nMemAvailable:   {} kB\nSwapCached:     {} kB\nSwapTotal:      {} kB\nSwapFree:       {} kB\n",
            kb(32_011), kb(available), kb(cached), kb(total), kb(free)
        )
    }

    #[test]
    fn what_sits_in_the_swap_is_not_room() {
        assert_eq!(left_mb(&text(14_382, 0, 8_191, 0), false), Some(6_191), "the freeze of 2027-01-01");
        assert_eq!(left_mb(&text(14_382, 0, 8_191, 7_191), false), Some(13_382));
        assert_eq!(left_mb(&text(14_382, 400, 8_191, 7_191), false), Some(13_782), "a page also in RAM is owed nothing");
        assert_eq!(left_mb(&text(3_000, 0, 8_191, 0), false), Some(0), "never below zero");
    }

    #[test]
    fn a_swap_absent_or_empty_changes_nothing() {
        assert_eq!(left_mb(&text(14_382, 0, 0, 0), false), Some(14_382));
        assert_eq!(left_mb(&text(14_382, 0, 8_191, 8_191), false), Some(14_382));
        assert_eq!(left_mb("MemAvailable: 2048 kB\n", false), Some(2), "a kernel built without swap");
        assert_eq!(left_mb("MemTotal: 2048 kB\n", false), None);
    }

    #[test]
    fn under_strict_overcommit_the_lower_wall_decides() {
        let t = "MemAvailable: 8192 kB\nCommitLimit: 6144 kB\nCommitted_AS: 2048 kB\n";
        assert_eq!(left_mb(t, true), Some(4));
        assert_eq!(left_mb(t, false), Some(8));
        assert_eq!(left_mb("MemAvailable: 8192 kB\n", true), Some(8));
    }
}
