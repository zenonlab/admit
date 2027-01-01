//! This program's own file, to start it again; and the keeper of a long-running program (`supervise`): started again
//! when it dies, replaced by its new file once nothing runs through the door.

use super::os;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

/// This program's own file. 🛑 NEVER `current_exe()` bare to start oneself again: on Linux, once an install has replaced
/// the running file, the kernel names the old one « <path> (deleted) » (2026-12-23: a queue never started, by that name).
/// The file now at that path is the one to start.
pub fn own_exe() -> io::Result<PathBuf> {
    std::env::current_exe().map(|p| replaced_exe(p, |q| q.is_file()))
}

fn replaced_exe(named: PathBuf, is_file: impl Fn(&Path) -> bool) -> PathBuf {
    let now = named.to_str().and_then(|n| n.strip_suffix(" (deleted)")).map(PathBuf::from);
    now.filter(|p| !is_file(&named) && is_file(p)).unwrap_or(named)
}

/// Every process running a program named `name`: its pid and the file it runs (`None`: unreadable from this account).
pub fn programs_named(name: &str) -> Vec<(u32, Option<PathBuf>)> {
    os::programs_named(name)
}

/// The build of the admit program in `file` (`admit_decide::build_of`); `None` = no mark in it, or unreadable.
pub fn build_of(file: &Path) -> Option<u64> {
    super::decide::build_of(&std::fs::read(file).ok()?)
}

/// What a supervisor does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Stay,
    Replace,
    Restart,
    /// Too many quick deaths: its own supervisor (the OS service manager) says so and tries later.
    GiveUp,
    Done,
}

/// `ended` = the child's exit code (`Some(None)`: a signal); `replaced` = another file stands at its path; `working` = a
/// job runs through the door. 🛑 NEVER replaced while a job runs: on 2026-12-23 a sentinel restarted beside a build took
/// the build's promise off every program's room, and they all fell in one second.
fn step(ended: Option<Option<i32>>, replaced: bool, working: bool, deaths: u32) -> Step {
    match ended {
        Some(Some(0)) => Step::Done,
        Some(_) if deaths >= QUICK_DEATHS => Step::GiveUp,
        Some(_) => Step::Restart,
        None if replaced && !working => Step::Replace,
        None => Step::Stay,
    }
}

const QUICK_DEATHS: u32 = 5;
/// A child that lived this long had started well: its death is the first of a new count.
const LIVED: Duration = Duration::from_secs(60);

fn deaths_after(deaths: u32, lived: Duration) -> u32 {
    if lived >= LIVED { 1 } else { deaths + 1 }
}

/// After a file that does not start, `waited` in front of its folder. Back before `REPROVE` = the folder moved: somebody
/// is installing there, which is no death. 🛑 NEVER count such a look: on 2026-12-23 (macOS CI) the few file moves of one
/// install used up every try in milliseconds, and the good file came to a supervisor that had left.
fn deaths_after_no_start(deaths: u32, waited: Duration) -> u32 {
    if waited < REPROVE { deaths } else { deaths + 1 }
}

/// DECLARED times. A new file may still be being written (nobody signals the end of a copy): looked at again after
/// `REPROVE`, `PROOFS` times, then only at the folder's next change. A proof that hangs is cut at `PROOF_MOST`. `NET` =
/// the safety net of a watch the system could not give.
const REPROVE: Duration = Duration::from_secs(5);
const PROOFS: u32 = 3;
const PROOF_MOST: Duration = Duration::from_secs(30);
const NET: Duration = Duration::from_secs(60);

type Stamp = (SystemTime, u64);

fn stamp(exe: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(exe).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// Whether the file at `exe` runs `probe` and answers 0: a broken or half-copied file never replaces a live program.
fn proven(exe: &Path, args: &[String], probe: &str) -> bool {
    let Ok(mut c) = Command::new(exe).args(args).arg(probe).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else {
        return false;
    };
    let _ = os::wait_any_exit(&[c.id()], None, Some(PROOF_MOST));
    if let Ok(Some(s)) = c.try_wait() {
        return s.success();
    }
    end(&mut c);
    false
}

fn end(c: &mut Child) {
    let _ = c.kill();
    let _ = c.wait();
}

fn working() -> bool {
    super::running().iter().any(|r| !r.lease)
}

/// Keeps `exe args --held-by <this pid>` running, and answers the code to exit with. Its death starts it again; a new
/// file at `exe`, proven by `exe args <probe>`, replaces it at the first moment no job runs through the door. The kernel
/// wakes it (the child's end, a change of the program's folder or of the ledger). This process never replaces ITSELF:
/// the OS service manager watches it, and a change here waits for the next session.
pub fn supervise(exe: &Path, args: &[String], probe: &str) -> u8 {
    let dir = exe.parent().unwrap_or(Path::new("."));
    let mut deaths = 0;
    'start: loop {
        let at = stamp(exe);
        let born = Instant::now();
        let folder = os::LedgerWatch::new(dir);
        let mut child = match Command::new(exe).args(args).arg("--held-by").arg(std::process::id().to_string()).spawn() {
            Ok(c) => c,
            Err(e) => {
                crate::err(format_args!("admit: {} does not start: {e}", exe.display()));
                let asked = Instant::now();
                let _ = os::wait_any_exit(&[], folder.as_ref(), Some(REPROVE));
                deaths = deaths_after_no_start(deaths, asked.elapsed());
                if deaths >= QUICK_DEATHS {
                    return 1;
                }
                continue 'start;
            }
        };
        let mut tried: (Option<Stamp>, u32) = (None, 0);
        loop {
            // Both watches stand BEFORE the look: a change made in between still wakes the wait.
            let folder = os::LedgerWatch::new(dir);
            let ledger = os::LedgerWatch::new(&super::ledger_dir());
            let ended = child.try_wait().ok().flatten().map(|s| s.code());
            if ended.is_some() {
                deaths = deaths_after(deaths, born.elapsed());
            }
            let now = stamp(exe).filter(|n| Some(*n) != at);
            if tried.0 != now {
                tried = (now, 0);
            }
            let fresh = now.is_some() && tried.1 < PROOFS;
            let busy = fresh && ended.is_none() && working();
            let mut most = NET;
            match step(ended, fresh, busy, deaths) {
                Step::Done => return 0,
                Step::GiveUp => {
                    crate::err(format_args!("admit: {} ended {deaths} times in a row (code {ended:?})", exe.display()));
                    return ended.flatten().and_then(|c| u8::try_from(c).ok()).filter(|c| *c != 0).unwrap_or(1);
                }
                Step::Restart => {
                    crate::err(format_args!("admit: {} ended (code {ended:?}), started again", exe.display()));
                    continue 'start;
                }
                Step::Replace if proven(exe, args, probe) => {
                    crate::err(format_args!("admit: {} was replaced: its new file takes over", exe.display()));
                    end(&mut child);
                    deaths = 0;
                    continue 'start;
                }
                Step::Replace => {
                    tried.1 += 1;
                    crate::err(format_args!("admit: the new {} does not pass its proof ({} of {PROOFS}): the running one stays", exe.display(), tried.1));
                    if tried.1 < PROOFS {
                        most = REPROVE;
                    }
                }
                Step::Stay => {}
            }
            let _ = os::wait_any_exit(&[child.id()], if busy { ledger.as_ref() } else { folder.as_ref() }, Some(most));
        }
    }
}

/// The supervised side: this process ends with `parent` (a supervisor killed never leaves a second program behind).
pub fn hold_while(parent: u32) {
    std::thread::spawn(move || {
        loop {
            let t = Instant::now();
            if os::wait_any_exit(&[parent], None, Some(NET)).is_err() {
                return;
            }
            // Back before the net = the kernel says it ended. A parent this process may not open lasts the whole net.
            if t.elapsed() + Duration::from_secs(1) < NET {
                std::process::exit(0);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_replaced_only_while_nothing_works_and_started_again_when_it_dies() {
        assert_eq!(step(None, false, false, 0), Step::Stay);
        assert_eq!(step(None, true, true, 0), Step::Stay, "never beside a running job (2026-12-23)");
        assert_eq!(step(None, true, false, 4), Step::Replace);
        assert_eq!(step(Some(Some(3)), true, true, 1), Step::Restart);
        assert_eq!(step(Some(None), false, false, 4), Step::Restart);
        assert_eq!(step(Some(Some(1)), false, false, 5), Step::GiveUp);
        assert_eq!(step(Some(Some(0)), true, false, 5), Step::Done);
    }

    #[test]
    fn only_quick_deaths_add_up() {
        assert_eq!(deaths_after(0, Duration::ZERO), 1);
        assert_eq!(deaths_after(3, LIVED - Duration::from_millis(1)), 4);
        assert_eq!(deaths_after(4, LIVED), 1);
    }

    #[test]
    fn a_folder_that_moves_is_an_install_never_a_death() {
        assert_eq!(deaths_after_no_start(4, Duration::from_millis(3)), 4);
        assert_eq!(deaths_after_no_start(4, REPROVE), 5);
    }

    #[test]
    fn a_program_replaced_while_it_runs_is_found_at_its_path() {
        let at = |named: &str, files: &[&str]| replaced_exe(named.into(), |q| files.iter().any(|f| Path::new(f) == q));
        assert_eq!(at("/b/admit (deleted)", &["/b/admit"]), Path::new("/b/admit"));
        assert_eq!(at("/b/admit", &["/b/admit"]), Path::new("/b/admit"));
        // Really named so, or nothing there now: the kernel's own answer.
        assert_eq!(at("/b/admit (deleted)", &["/b/admit (deleted)", "/b/admit"]), Path::new("/b/admit (deleted)"));
        assert_eq!(at("/b/admit (deleted)", &[]), Path::new("/b/admit (deleted)"));
        assert_eq!(own_exe().unwrap(), std::env::current_exe().unwrap());
    }
}
