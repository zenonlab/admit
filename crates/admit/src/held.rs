//! What the door counts for one decision: what every job holds, and the memory left for this one.
use super::*;

/// What every ledger job holds (FIRST, in `entries` order: `run` names a job to ask by its index), then the reserves, and each ledger job's processor time in ms
/// (`None` = unreadable: never called idle). The WSL units' memory AND processor time come from the SAME read.
pub(crate) fn held_from(entries: &[(PathBuf, u32, admit_decide::Entry)], settings: &Settings) -> (Vec<Held>, Vec<Option<u64>>) {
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
        held.push(Held { name: name.clone(), max_mb: *cap, used_mb: shared_use(&used) });
    }
    (held, cpu)
}

/// Several processes of the same name share ONE cap (a VM's helpers): their use adds up. One of them unreadable =
/// `None`, the whole cap counted.
fn shared_use(used: &[Option<u64>]) -> Option<u64> {
    used.iter().try_fold(0u64, |a, u| u.map(|v| a.saturating_add(v)))
}

/// The WSL machine's commit (MB) as Windows counts it, then its Linux's own memory, read in that order
/// (`admit_decide::guest::left_inside`). One `wsl.exe` start (~0.2 s), whatever the number of jobs.
pub(crate) fn wsl_memory(distro: &str) -> (Option<u64>, Option<(u64, u64)>) {
    let host = os::processes_named("vmmemWSL").first().copied().flatten();
    let files: Vec<String> = admit_decide::guest::GUEST_FILES.iter().map(|f| f.to_string()).collect();
    (host, admit_decide::guest::guest_memory(&os::wsl_head(distro, &files)))
}

/// « Memory left » for THIS request. A job that runs inside WSL (`Request::wsl_unit`) and does not fit as Windows
/// counts also has what its Linux already freed (`admit_decide::guest`): `read` is asked only then, never for a
/// request that fits or runs elsewhere. 🛑 `left` was read BEFORE (an argument): never read it again after `read`.
pub(crate) fn left_for(left: Option<u64>, held: &[Held], floor_mb: u64, req: &Request, read: impl FnOnce(&str) -> (Option<u64>, Option<(u64, u64)>)) -> Option<u64> {
    let asks = req.max_mb.saturating_add(req.beside_mb);
    let distro = req.wsl_unit.and_then(admit_decide::parse_wsl_unit).map(|(d, _)| d);
    let (Some(l), Some(distro)) = (left, distro) else { return left };
    if admit_decide::admit_request(left, held, floor_mb, asks, req.lease).is_ok() {
        return left;
    }
    let (host, guest) = read(distro);
    Some(admit_decide::guest::left_inside(l, host, guest, asks, floor_mb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processes_of_one_name_add_up_under_their_one_cap() {
        assert_eq!(shared_use(&[Some(300), Some(40)]), Some(340));
        assert_eq!(shared_use(&[Some(300), None]), None);
    }

    #[test]
    fn only_a_job_inside_wsl_that_does_not_fit_counts_what_its_linux_freed() {
        let vm = Request { name: "vm", max_mb: 2600, wsl_unit: Some("arch/vm.scope"), ..Default::default() };
        let freed = |d: &str| {
            assert_eq!(d, "arch");
            (Some(5000), Some((12000, 8500)))
        };
        // 4200 left, 2600 + 3072 needed: refused as Windows counts, admitted with the 1500 its Linux freed.
        assert_eq!(left_for(Some(4200), &[], 3072, &vm, freed), Some(5700));
        let never = |_: &str| panic!("WSL asked for nothing");
        assert_eq!(left_for(Some(5672), &[], 3072, &vm, never), Some(5672), "it fits already");
        assert_eq!(left_for(Some(4200), &[], 3072, &Request { wsl_unit: None, ..vm.clone() }, never), Some(4200), "it runs elsewhere");
        assert_eq!(left_for(Some(0), &[], 3072, &Request { lease: true, ..vm.clone() }, never), Some(0), "a lease asks no room");
        assert_eq!(left_for(None, &[], 3072, &vm, never), None, "unreadable stays unreadable");
        // What the other jobs may still take is counted before.
        let other = [Held { name: "x".into(), max_mb: 1000, used_mb: Some(0) }];
        assert_eq!(left_for(Some(5672), &other, 3072, &vm, freed), Some(7172));
    }
}
