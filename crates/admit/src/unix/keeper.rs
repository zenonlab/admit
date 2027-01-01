//! Unix: a job never outlives its owner, whatever ended the owner (`kill -9`, a panic, `exit`) or whoever it is: every
//! job starts through `admit::run`, and this is its one place. Windows has it from the kernel (KILL_ON_JOB_CLOSE).
//!
//! The job is born with a KEEPER in its own process group: a shell that reads a pipe only the owner's `Hold` keeps open.
//! The `Hold` dropped, or its process gone, the kernel closes the pipe and the keeper ends the whole scope, then the
//! group. No clock, no look at anyone's state, no pid that could have been given to a stranger.
//!
//! 🛑 Born between the job's fork and its exec, never after the spawn: no instant exists where the job runs unkept.
//! 🛑 NEVER PR_SET_PDEATHSIG instead: it follows the THREAD that started the job, and ends its first process only.
//! 🛑 NEVER a program of our own instead of the shell: this is a library, the program around it may be any.
use std::ffi::{CString, c_char, c_int};
use std::fs::File;
use std::io::{self, PipeWriter, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

/// A line or the end of the pipe: the same. `cgroup.kill` ends every process of the scope at once (Linux 5.14+), those
/// that left the group included; `0` is the keeper's own group, the job's.
///
/// 🛑 The signals that ask a whole session or service to end are ignored: they reach the keeper and the owner together
/// (the keeper lives where the owner does, not in the scope), and a keeper that obeyed them left the job alone. The
/// owner gone, it ends by itself.
const KEEP: &str = "trap '' TERM HUP INT; read -r _; echo 1 > \"$1\"; kill -KILL 0";
const SHELL: &str = "/bin/sh";

unsafe extern "C" {
    fn fork() -> c_int;
    fn setpgid(pid: c_int, group: c_int) -> c_int;
    fn getpgrp() -> c_int;
    fn dup2(from: c_int, to: c_int) -> c_int;
    fn execve(path: *const c_char, argv: *const *const c_char, envp: *const *const c_char) -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn _exit(code: c_int) -> !;
}

/// The owner's end of the pipe.
pub struct Owner(PipeWriter);

impl Owner {
    /// Ends the job now (what dropping this does too).
    pub fn end(&self) {
        let _ = (&self.0).write_all(b"\n");
    }
}

/// The strings of one `execve`, made before the fork: nothing may be allocated after it.
struct Exec {
    argv: [*const c_char; 6],
    _kept: Vec<CString>,
}
// SAFETY: the pointers name the heap text of `_kept`, which moves with them and never changes.
unsafe impl Send for Exec {}
// SAFETY: as above, only ever read.
unsafe impl Sync for Exec {}

/// Gives `cmd` its keeper. `scope` = the folder of the job's scope, where it has one. 🛑 MUST be the FIRST `pre_exec` of
/// `cmd`: a descriptor a later one passes on to the job (its life lock) would be kept open by the keeper as well.
pub fn keep(cmd: &mut Command, scope: Option<&Path>) -> io::Result<Owner> {
    let (read, write) = io::pipe()?;
    let null = File::options().write(true).open("/dev/null")?;
    // Asked here: once forked, a shell that cannot start has nobody left to tell.
    File::open(SHELL)?;
    let kill = scope.map(|s| s.join("cgroup.kill")).unwrap_or_default();
    let kept = [SHELL.as_bytes(), b"-c", KEEP.as_bytes(), b"admit-keeper", kill.as_os_str().as_bytes()].map(CString::new).into_iter().collect::<Result<Vec<_>, _>>()?;
    let mut argv = [std::ptr::null(); 6];
    for (slot, text) in argv.iter_mut().zip(&kept) {
        *slot = text.as_ptr();
    }
    let exec = Exec { argv, _kept: kept };
    // SAFETY: no failure mode.
    let owners_group = unsafe { getpgrp() };
    // SAFETY: runs between fork and exec, on async-signal-safe calls and memory made before the fork only.
    unsafe {
        cmd.pre_exec(move || {
            let exec = &exec;
            // The keeper ends its whole group: never the one of the owner, its shell and its neighbours.
            if getpgrp() == owners_group && setpgid(0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            // Two forks: the keeper is nobody's child, the job never finds one it did not start.
            let middle = fork();
            if middle < 0 {
                return Err(io::Error::last_os_error());
            }
            if middle == 0 {
                let keeper = fork();
                if keeper != 0 {
                    _exit(c_int::from(keeper < 0));
                }
                // The job's own output closes when the job ends, never when its keeper does.
                if dup2(read.as_raw_fd(), 0) == 0 && dup2(null.as_raw_fd(), 1) == 1 && dup2(null.as_raw_fd(), 2) == 2 {
                    execve(exec.argv[0], exec.argv.as_ptr(), [std::ptr::null()].as_ptr());
                }
                _exit(127)
            }
            let mut ended = 0;
            if waitpid(middle, &mut ended, 0) != middle || ended != 0 {
                return Err(io::Error::from_raw_os_error(11));
            }
            Ok(())
        });
    }
    Ok(Owner(write))
}
