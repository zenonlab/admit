//! The kernel's warning before a box's cap (Windows 8+), and its rearming.

use super::{HANDLE, LIMIT_JOB_MEMORY, MB, QueryInformationJobObject, SetInformationJobObject};

const NOTIFICATION_LIMIT_CLASS: i32 = 12;
const LIMIT_VIOLATION_CLASS: i32 = 13;

/// JOBOBJECT_LIMIT_VIOLATION_INFORMATION: 80 bytes, eight-byte aligned. Its content is not needed, reading it is.
type Violation = [u64; 10];

#[repr(C)]
#[derive(Default)]
struct NotificationLimit {
    io_read: u64,
    io_write: u64,
    job_time: i64,
    job_memory: u64,
    tolerance: u32,
    tolerance_interval: u32,
    flags: u32,
}

/// Warns when `job` holds more than `at_mb` (`None` = no warning).
/// 🛑 The violation already reported is READ first: until then the kernel sends no other warning for this job
/// (measured 2026-12-23: a program growing fast was refused at its second cap with memory left, the warning
/// halfway to it never came).
pub(super) fn set(job: HANDLE, at_mb: Option<u64>) {
    let (mut seen, mut ret): (Violation, u32) = ([0; 10], 0);
    // SAFETY: a local of the documented size.
    unsafe { QueryInformationJobObject(job, LIMIT_VIOLATION_CLASS, seen.as_mut_ptr().cast(), std::mem::size_of::<Violation>() as u32, &mut ret) };
    let mut n = NotificationLimit { tolerance: 1, tolerance_interval: 1, ..Default::default() };
    if let Some(mb) = at_mb {
        n.job_memory = mb.max(1) * MB as u64;
        n.flags = LIMIT_JOB_MEMORY;
    }
    // SAFETY: a local of the documented size. Lost or refused, the kernel's low-memory event still rebalances.
    unsafe { SetInformationJobObject(job, NOTIFICATION_LIMIT_CLASS, (&n as *const NotificationLimit).cast(), std::mem::size_of::<NotificationLimit>() as u32) };
}
