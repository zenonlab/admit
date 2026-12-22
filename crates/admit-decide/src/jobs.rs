//! What admit says about one job: whether `admit jobs` lists it, and the code its end gives the caller.

/// Whether `admit jobs` lists a registered entry. 🛑 A LEASE is never listed: it is memory declared, no work
/// running. 2026-12-20: the agent's end-of-turn reminder told it to stop the idle build dirs' lease as « heavy
/// work », and the OS updates (`admit jobs` = postpone) would wait forever behind a lease that never ends.
pub fn listed_as_work(priority: u8, below: u8, lease: bool) -> bool {
    priority < below && !lease
}

/// The code a job's end gives the caller, and what to say when a signal ended it (`name`, never silent). A shell's own
/// rule: 128 + the signal. 🛑 NEVER 1 for a signal: 2026-12-22, QEMU died of a segmentation fault on a GitHub runner,
/// admit answered 1 without a word, and the journal held nothing to read. No code and no signal = 1.
pub fn ended(name: &str, code: Option<i32>, signal: Option<i32>) -> (i32, Option<String>) {
    match (code, signal) {
        (Some(c), _) => (c, None),
        (None, Some(s)) => (128 + s, Some(format!("admit: {name}: killed by signal {s} (exit {})", 128 + s))),
        (None, None) => (1, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lease_is_never_listed_as_work() {
        assert!(listed_as_work(1, 2, false));
        assert!(!listed_as_work(1, 2, true), "a lease is memory declared, no work");
        assert!(!listed_as_work(2, 2, false), "below means strictly below");
        assert!(listed_as_work(254, u8::MAX, false));
    }

    #[test]
    fn a_signal_is_said_by_name_and_never_answers_one() {
        assert_eq!(ended("bench VM", Some(7), None), (7, None));
        assert_eq!(ended("bench VM", None, Some(11)), (139, Some("admit: bench VM: killed by signal 11 (exit 139)".into())));
        assert_eq!(ended("bench VM", None, None), (1, None));
    }
}
