//! The ONE door that ends a process or a process group by signal: the kernel's own call, never the `kill` program.
//!
//! 🛑 NEVER `Command::new("kill")` for a group: the program of Ubuntu 24.04 (procps 4.0.4) reads `kill -KILL -1398999`
//! as `-1`, EVERY process of the machine (measured with strace: `kill(-1, …)`). Paid on 2026-12-23: a build that had
//! ended green, run as root on a server, ended docker, the databases, the phone line and sshd, twice. Arch's `kill`
//! (util-linux) reads it right, so no test there could see it. Shared gate `group-kill` of assay.
#[cfg(unix)]
use admit_decide::signal_target;

/// Ends the whole group led by `leader`, and only it (SIGKILL). `false`: nothing was signalled (already gone, or a
/// number that names no group of ours).
#[cfg(unix)]
pub fn end_group(leader: u32) -> bool {
    signal_target(leader, true).is_some_and(send)
}

/// Ends one process (SIGKILL), never its tree. `false`: nothing was signalled.
#[cfg(unix)]
pub fn end_one(pid: u32) -> bool {
    signal_target(pid, false).is_some_and(send)
}

#[cfg(unix)]
fn send(target: i32) -> bool {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const SIGKILL: i32 = 9;
    // SAFETY: a plain system call; `signal_target` never yields 0 (our own group) nor -1 (every process).
    unsafe { kill(target, SIGKILL) == 0 }
}

/// Windows has no signal: a tree there ends with its job object, so nothing is ever ended here, and it is said.
#[cfg(windows)]
pub fn end_group(_: u32) -> bool {
    false
}

/// Windows has no signal: nothing is ever ended here, and it is said.
#[cfg(windows)]
pub fn end_one(_: u32) -> bool {
    false
}

#[cfg(test)]
#[cfg(windows)]
mod tests {
    #[test]
    fn windows_never_claims_to_have_signalled_anything() {
        assert!(!super::end_group(std::process::id()) && !super::end_one(std::process::id()));
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::{Command, Stdio};

    /// The pipe ends only when BOTH the leader and the child it started are gone: the kernel says it, no timer. A child
    /// left alive writes `late` before it ends. Sabotage: the leader alone signalled (`signal_target(leader, false)`).
    #[test]
    fn ending_a_group_ends_its_leader_and_what_it_started_only() {
        let mut stranger = Command::new("cat").stdin(Stdio::piped()).process_group(0).spawn().unwrap();
        let mut leader = Command::new("sh").args(["-c", "(sleep 20; echo late) & echo ready; wait"]).stdout(Stdio::piped()).process_group(0).spawn().unwrap();
        let mut out = BufReader::new(leader.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        assert!(end_group(leader.id()));
        out.read_to_string(&mut line).unwrap();
        assert_eq!(line, "ready\n", "what the leader had started lived on");
        assert_eq!(leader.wait().unwrap().signal(), Some(9));
        assert!(stranger.try_wait().unwrap().is_none(), "a group that is not the one named was ended");
        assert!(end_one(stranger.id()));
        assert_eq!(stranger.wait().unwrap().signal(), Some(9));
        // The stranger, collected just above; never the group: its orphan waits for init to collect it, a moment later.
        assert!(!end_one(stranger.id()), "a process already gone is said");
    }
}
