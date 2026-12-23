//! What runs through the door, for a human or a tool asking (`admit jobs`, `admit status`).

use super::*;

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
/// 🛑 Read UNDER the machine lock: a job runs a moment before its entry is written (its pid names the entry), both under
/// that lock. Read without it, « nothing is running » was answered while a job was starting (2026-12-22, Linux CI): an
/// updater that waits for heavy work to end would have gone on. A lock that cannot be taken (no ledger yet) never blocks.
pub fn running() -> Vec<Running> {
    running_in(&ledger_dir())
}

fn running_in(dir: &Path) -> Vec<Running> {
    let _starting = os::MachineLock::take(dir);
    live_entries(dir)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Red without the lock in `running_in`: it answers « nothing » while a job is being started.
    #[test]
    fn the_jobs_are_listed_only_once_a_starting_job_is_written() {
        let dir = std::env::temp_dir().join(format!("admit-listing-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let starting = os::MachineLock::take(&dir).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let asked = dir.clone();
        let asker = std::thread::spawn(move || tx.send(running_in(&asked)).unwrap());
        assert!(rx.recv_timeout(std::time::Duration::from_millis(300)).is_err(), "answered while a job was starting");
        drop(starting);
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap(), vec![]);
        asker.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(running_in(&dir), vec![], "no ledger yet: an answer, never a wait");
    }
}
