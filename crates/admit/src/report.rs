//! The wait report (`ADMIT_WAIT_REPORT`), written by admit ALONE: what a caller that times its children (a test bench)
//! must take off its limit (`wait`, `done`), and the cores a job was refused (`cores`).

use crate::{me, unix_ms};
use std::fs;
use std::path::{Path, PathBuf};

/// The file a caller names (`ADMIT_WAIT_REPORT`) to learn how long its jobs waited at the door: a bench takes that
/// time off its limit (a Linux caller under WSL adds it to WSLENV with `/p` for a Windows admit). Format: `admit_decide::wait_line`.
pub const WAIT_REPORT_VAR: &str = "ADMIT_WAIT_REPORT";

/// This request's two lines of the wait report: `wait` when it first waits, `done` when `run` returns (dropped).
/// No report named, or unwritable: nothing, the door's decision never depends on it.
pub(crate) struct WaitReport(pub(crate) Option<(PathBuf, String)>);

impl WaitReport {
    pub(crate) fn waiting(&mut self) {
        self.waiting_as(me());
    }

    fn waiting_as(&mut self, id: String) {
        if self.0.is_some() {
            return;
        }
        let Some(p) = std::env::var_os(WAIT_REPORT_VAR).filter(|v| !v.is_empty()).map(PathBuf::from) else { return };
        if append(&p, &admit_decide::wait_line(false, &id, unix_ms())).is_ok() {
            self.0 = Some((p, id));
        }
    }
}

/// A wait for room done OUTSIDE `run` (a caller that waits on its own: forge's arbiter, its make-room), declared in
/// the SAME report so a bench takes it off its limit too (2026-12-20: a bench step cut at 60 s, its build green, the
/// wait spent in forge's own loop reported nowhere). Opens when made, closes when dropped. `tag` keeps its id apart
/// from this process's own `run` waits. 🛑 The ONE writer of the report: a caller never appends a line itself.
pub struct Waiting(#[allow(dead_code, reason = "held for its Drop: the `done` line")] WaitReport);

/// Opens a declared wait (see `Waiting`); nothing when no report is named.
pub fn waiting(tag: &str) -> Waiting {
    let mut w = WaitReport(None);
    w.waiting_as(format!("{}-{tag}", me()));
    Waiting(w)
}

impl Drop for WaitReport {
    fn drop(&mut self) {
        if let Some((p, id)) = self.0.take() {
            let _ = append(&p, &admit_decide::wait_line(true, &id, unix_ms()));
        }
    }
}

fn append(p: &Path, line: &str) -> std::io::Result<()> {
    use std::io::Write;
    fs::OpenOptions::new().create(true).append(true).open(p)?.write_all(line.as_bytes())
}

/// Says in the caller's report that a job started with `granted` cores of the `asked` it could use: a bench that cuts
/// it at its limit knows the machine was taken, not the code slow (2026-12-20: a build given 1 core of 7, cut, counted
/// red). Nothing when the grant is full or no report is named. For a caller that counts jobs itself (forge's arbiter,
/// bounded by memory); `run` says its own.
pub fn granted_cores(granted: u32, asked: u32) {
    let Some(p) = std::env::var_os(WAIT_REPORT_VAR).filter(|v| !v.is_empty()) else { return };
    if let Some(l) = admit_decide::cores::cores_line(granted, asked) {
        let _ = append(Path::new(&p), &l);
    }
}
