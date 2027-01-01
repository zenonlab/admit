//! The job object that holds one running job: its peak, whether it hit its ceiling, that ceiling raised.

use super::*;

/// The job object holding a running job; closing it ends the tree (KILL_ON_JOB_CLOSE).
pub struct Kernel(pub(super) Owned);

impl Kernel {
    /// Nothing to ask: the job object is ours alone, its handle closing ends the tree (KILL_ON_JOB_CLOSE), our death included.
    pub fn end(&self) {}

    /// PeakJobMemoryUsed of the job (MB): the most its processes ever committed at once, kept by the kernel
    /// for the job's whole life, read after the exit too.
    pub fn peak_mb(&self, _pid: u32) -> Option<u64> {
        let mut info = ExtendedLimit::default();
        // SAFETY: our open job handle; `info` is a local of the exact size passed.
        let ok = unsafe { QueryInformationJobObject((self.0).0, EXTENDED_LIMIT_CLASS, (&mut info as *mut ExtendedLimit).cast(), std::mem::size_of::<ExtendedLimit>() as u32, std::ptr::null_mut()) };
        (ok != 0).then(|| info.peak_job_memory as u64 / (1024 * 1024))
    }

    /// Did the job hit its ceiling? The kernel's peak counts the REFUSED commit too (measured 06/12/2026: a
    /// child trying 300 MB under a 64 MB job => PeakJobMemoryUsed 301 MB), so peak > ceiling = a try refused.
    pub fn hit(&self, pid: u32, max_mb: u64) -> Option<bool> {
        self.peak_mb(pid).map(|p| p > max_mb)
    }

    /// Raises the ceiling of the running job from `from_mb` to `to_mb`: the WSL unit its memory lives in, then the box it
    /// was born in, by what it gains (`boxes::widen`), then its own job. `Some(false)` = certainly not raised, `None` = unknown.
    pub fn raise(&self, pid: u32, _key: &str, unit: Option<(&str, &str)>, from_mb: u64, to_mb: u64) -> Option<bool> {
        if let Some((distro, unit)) = unit {
            match wsl::raise_unit(distro, unit, to_mb) {
                Some(true) => {}
                not => return not,
            }
        }
        // SAFETY: plain call, the handle is owned.
        if let Some(p) = Owned::new(unsafe { OpenProcess(QUERY_LIMITED, 0, pid) }) {
            boxes::widen(p.0, to_mb.saturating_sub(from_mb));
        }
        let set = boxes::limits((self.0).0).is_some_and(|mut x| {
            x.job_memory = to_mb.saturating_mul(MB).min(usize::MAX as u64) as usize;
            // SAFETY: our open job handle; `x` is a local of the documented size, every other limit as it was read.
            unsafe { SetInformationJobObject((self.0).0, EXTENDED_LIMIT_CLASS, (&x as *const ExtendedLimit).cast(), std::mem::size_of::<ExtendedLimit>() as u32) != 0 }
        });
        // Refused after its unit was raised: the unit may take more, so the bigger ceiling stays counted.
        if set { Some(true) } else { unit.is_none().then_some(false) }
    }
}
