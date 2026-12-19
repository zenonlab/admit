//! Windows: commit left (GlobalMemoryStatusEx), processes by name (Toolhelp), their private commit
//! (GetProcessMemoryInfo), the hard ceiling (a named job object with JOB_OBJECT_LIMIT_JOB_MEMORY and
//! KILL_ON_JOB_CLOSE), the machine lock (a Global named mutex), waiting (WaitForMultipleObjects).
//! Signatures and structures from Microsoft's Win32 documentation; every call writes only into locals of
//! the size given.
#![allow(unsafe_code, non_snake_case, clippy::upper_case_acronyms)]

use std::ffi::{OsStr, c_void};
use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

type HANDLE = *mut c_void;
const INVALID: HANDLE = -1isize as HANDLE;

#[repr(C)]
struct MemoryStatusEx {
    length: u32,
    load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page_file: u64,
    avail_page_file: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_extended: u64,
}

#[repr(C)]
struct ProcessEntry32W {
    size: u32,
    usage: u32,
    pid: u32,
    heap: usize,
    module: u32,
    threads: u32,
    parent: u32,
    pri: i32,
    flags: u32,
    exe: [u16; 260],
}

#[repr(C)]
struct ThreadEntry32 {
    size: u32,
    usage: u32,
    tid: u32,
    owner: u32,
    base_pri: i32,
    delta_pri: i32,
    flags: u32,
}

#[repr(C)]
#[derive(Default)]
struct MemoryCounters {
    cb: u32,
    faults: u32,
    peak_ws: usize,
    ws: usize,
    peak_paged: usize,
    paged: usize,
    peak_nonpaged: usize,
    nonpaged: usize,
    pagefile: usize,
    peak_pagefile: usize,
    private: usize,
}

#[repr(C)]
#[derive(Default)]
struct BasicLimit {
    per_process_time: i64,
    per_job_time: i64,
    flags: u32,
    min_ws: usize,
    max_ws: usize,
    active_processes: u32,
    affinity: usize,
    priority: u32,
    scheduling: u32,
}

#[repr(C)]
#[derive(Default)]
struct ExtendedLimit {
    basic: BasicLimit,
    io: [u64; 6],
    process_memory: usize,
    job_memory: usize,
    peak_process_memory: usize,
    peak_job_memory: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalMemoryStatusEx(b: *mut MemoryStatusEx) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
    fn Process32FirstW(s: HANDLE, e: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(s: HANDLE, e: *mut ProcessEntry32W) -> i32;
    fn Thread32First(s: HANDLE, e: *mut ThreadEntry32) -> i32;
    fn Thread32Next(s: HANDLE, e: *mut ThreadEntry32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> HANDLE;
    fn OpenThread(access: u32, inherit: i32, tid: u32) -> HANDLE;
    fn ResumeThread(t: HANDLE) -> u32;
    fn K32GetProcessMemoryInfo(p: HANDLE, c: *mut MemoryCounters, cb: u32) -> i32;
    fn GetProcessTimes(p: HANDLE, creation: *mut u64, exit: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn GetExitCodeProcess(p: HANDLE, code: *mut u32) -> i32;
    fn GetLastError() -> u32;
    fn CloseHandle(h: HANDLE) -> i32;
    fn CreateMutexExW(attr: *mut SecurityAttributes, name: *const u16, flags: u32, access: u32) -> HANDLE;
    fn LocalFree(m: *mut c_void) -> *mut c_void;
    #[cfg(test)]
    fn OpenMutexW(access: u32, inherit: i32, name: *const u16) -> HANDLE;
    fn WaitForSingleObject(h: HANDLE, ms: u32) -> u32;
    fn WaitForMultipleObjects(n: u32, h: *const HANDLE, all: i32, ms: u32) -> u32;
    fn ReleaseMutex(h: HANDLE) -> i32;
    fn CreateJobObjectW(attr: *mut c_void, name: *const u16) -> HANDLE;
    fn OpenJobObjectW(access: u32, inherit: i32, name: *const u16) -> HANDLE;
    fn SetInformationJobObject(j: HANDLE, class: i32, info: *const c_void, len: u32) -> i32;
    fn QueryInformationJobObject(j: HANDLE, class: i32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
    fn AssignProcessToJobObject(j: HANDLE, p: HANDLE) -> i32;
    fn TerminateProcess(p: HANDLE, code: u32) -> i32;
    fn GetCurrentProcessId() -> u32;
    fn FindFirstChangeNotificationW(path: *const u16, subtree: i32, filter: u32) -> HANDLE;
    fn FindCloseChangeNotification(h: HANDLE) -> i32;
}

#[link(name = "pdh")]
unsafe extern "system" {
    fn PdhOpenQueryW(source: *const u16, user: usize, query: *mut HANDLE) -> u32;
    fn PdhAddEnglishCounterW(query: HANDLE, path: *const u16, user: usize, counter: *mut HANDLE) -> u32;
    fn PdhCollectQueryData(query: HANDLE) -> u32;
    fn PdhGetFormattedCounterArrayW(counter: HANDLE, format: u32, size: *mut u32, count: *mut u32, items: *mut PdhItem) -> u32;
    fn PdhCloseQuery(query: HANDLE) -> u32;
}

/// PDH_FMT_COUNTERVALUE_ITEM_W with a PDH_FMT_LARGE value: name, status, 8-byte aligned union.
#[repr(C)]
struct PdhItem {
    name: *const u16,
    status: u32,
    value: i64,
}

const PDH_FMT_LARGE: u32 = 0x0400;
const PDH_MORE_DATA: u32 = 0x8000_07D2;
const QUERY_LIMITED: u32 = 0x1000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const JOB_QUERY: u32 = 0x0004;
const THREAD_SUSPEND_RESUME: u32 = 0x0002;
const STILL_ACTIVE: u32 = 259;
const ERROR_ACCESS_DENIED: u32 = 5;
const WAIT_OBJECT_0: u32 = 0;
/// What the door does with the machine lock: wait on it, release it (OpenMutexW: SYNCHRONIZE is what a mutex needs).
const LOCK_ACCESS: u32 = SYNCHRONIZE | 0x0001; // | MUTEX_MODIFY_STATE
/// The machine lock's DACL: SYSTEM and administrators all rights, every signed-in user (AU) LOCK_ACCESS.
const LOCK_SDDL: &str = "D:(A;;0x1F0001;;;SY)(A;;0x1F0001;;;BA)(A;;0x100001;;;AU)";

/// SECURITY_ATTRIBUTES (minwinbase.h).
#[repr(C)]
struct SecurityAttributes {
    length: u32,
    descriptor: *mut c_void,
    inherit: i32,
}
const WAIT_ABANDONED: u32 = 0x80;
const INFINITE: u32 = u32::MAX;
const CREATE_SUSPENDED: u32 = 0x4;
const EXTENDED_LIMIT_CLASS: i32 = 9;
const PROCESS_ID_LIST_CLASS: i32 = 3;
/// JobObjectBasicAccountingInformation: TotalUserTime, TotalKernelTime (100 ns units) first.
const BASIC_ACCOUNTING_CLASS: i32 = 1;
const LIMIT_JOB_MEMORY: u32 = 0x200;
/// JOB_OBJECT_LIMIT_PRIORITY_CLASS: every process of the job runs at `BasicLimit::priority` (Microsoft,
/// JOBOBJECT_BASIC_LIMIT_INFORMATION); the rank's weight, DESIGN.md section 10.
const LIMIT_PRIORITY_CLASS: u32 = 0x20;
const LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
const MB: u64 = 1024 * 1024;

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// An owned handle, closed once.
struct Owned(HANDLE);
impl Owned {
    fn new(h: HANDLE) -> Option<Owned> {
        (!h.is_null() && h != INVALID).then_some(Owned(h))
    }
}
// SAFETY: a kernel handle is a process-wide number, valid from any thread (Microsoft, "Handles and Objects");
// Owned is never shared (&) for writing, so moving it to another thread is sound. Without this a Hold could not
// be watched on another thread than the one that started the job (Job::into_parts's whole purpose).
unsafe impl Send for Owned {}
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: a handle this module opened and owns, closed exactly once.
        unsafe { CloseHandle(self.0) };
    }
}

pub fn default_settings_path() -> PathBuf {
    program_data().join("machine.conf")
}

pub fn default_ledger_dir() -> PathBuf {
    program_data().join("ledger")
}

pub fn default_learned_dir() -> PathBuf {
    program_data().join("learned")
}

fn program_data() -> PathBuf {
    // Read from the system, never written here (every Windows sets ProgramData; ALLUSERSPROFILE is its old
    // name; a process started with an empty environment falls back to the temp folder, still shared).
    let base = std::env::var_os("ProgramData").or_else(|| std::env::var_os("ALLUSERSPROFILE")).map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("admit")
}

pub fn make_ledger_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)
}

pub fn memory_left_mb() -> Option<u64> {
    let mut m = MemoryStatusEx { length: std::mem::size_of::<MemoryStatusEx>() as u32, load: 0, total_phys: 0, avail_phys: 0, total_page_file: 0, avail_page_file: 0, total_virtual: 0, avail_virtual: 0, avail_extended: 0 };
    // SAFETY: `m` is a local of the documented size, `length` set as required.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return None;
    }
    // Commit left is the wall with no page file (Windows refuses every allocation past it); RAM available
    // is the wall with one (past it, the machine pages instead of freezing, still slow): the lower decides.
    Some(m.avail_page_file.min(m.avail_phys) / MB)
}

/// Private commit (MB) of every process whose executable is `name` (case-insensitive, with or without
/// `.exe`); `None` per process = present but unreadable (its whole cap is then reserved).
pub fn processes_named(name: &str) -> Vec<Option<u64>> {
    let want = name.trim_end_matches(".exe").to_ascii_lowercase();
    let mut out = Vec::new();
    each_process(|pid, exe| {
        if exe.trim_end_matches(".exe").to_ascii_lowercase() == want {
            out.push(process_private_mb(pid));
        }
    });
    // 🛑 A pool the door reserves usually runs as SYSTEM (vmmemWSL, a RAM disk service): OpenProcess is refused
    //    (error 5, measured 07/12/2026), the whole cap was then counted ON TOP of what memory left already
    //    subtracts, every request was refused, so no reserve was ever written, and the PC froze when those
    //    pools grew uncounted. The Process performance object gives the same private commit with no handle.
    //    Used only when a handle is refused, and only when it sees exactly as many processes.
    if out.iter().any(Option::is_none)
        && let Some(seen) = pdh_private_mb(&want)
        && seen.len() == out.len()
    {
        return seen.into_iter().map(Some).collect();
    }
    out
}

/// `\Process(*)\Private Bytes` of every instance named `want` or `want#n` (the counter's own numbering of
/// same-named processes); `None` = the counters cannot be read.
fn pdh_private_mb(want: &str) -> Option<Vec<u64>> {
    Some(pdh_every_private_mb()?.into_iter().filter(|(n, _)| n.to_ascii_lowercase() == want).map(|(_, mb)| mb).collect())
}

/// Private commit MB of every process of the machine, by program name, for a refusal to name who holds the
/// memory outside the door. The counters, never a handle: the biggest pools run as SYSTEM (vmmemWSL, a RAM
/// disk) and OpenProcess refuses them (measured 07/12/2026). Empty when the counters cannot be read.
pub fn every_process_mb() -> Vec<(String, u64)> {
    pdh_every_private_mb().unwrap_or_default().into_iter().filter(|(n, _)| !matches!(n.as_str(), "_Total" | "Idle")).collect()
}

/// `\Process(*)\Private Bytes` (English path, any Windows language): (program name without `#n`, MB) per instance.
fn pdh_every_private_mb() -> Option<Vec<(String, u64)>> {
    let mut q: HANDLE = std::ptr::null_mut();
    // SAFETY: out-parameters are locals; the query is closed by the guard below.
    if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut q) } != 0 {
        return None;
    }
    struct Query(HANDLE);
    impl Drop for Query {
        fn drop(&mut self) {
            // SAFETY: a query opened above, closed once.
            unsafe { PdhCloseQuery(self.0) };
        }
    }
    let q = Query(q);
    let path = wide(OsStr::new("\\Process(*)\\Private Bytes"));
    let mut c: HANDLE = std::ptr::null_mut();
    // SAFETY: path is NUL-terminated; out-parameter local.
    if unsafe { PdhAddEnglishCounterW(q.0, path.as_ptr(), 0, &mut c) } != 0 || unsafe { PdhCollectQueryData(q.0) } != 0 {
        return None;
    }
    let (mut size, mut count) = (0u32, 0u32);
    // SAFETY: first call with no buffer asks the size, as documented.
    if unsafe { PdhGetFormattedCounterArrayW(c, PDH_FMT_LARGE, &mut size, &mut count, std::ptr::null_mut()) } != PDH_MORE_DATA {
        return None;
    }
    // u64 buffer: 8-byte alignment of the items; the names live after them in the same buffer.
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    let items = buf.as_mut_ptr() as *mut PdhItem;
    // SAFETY: the buffer has at least `size` bytes, as the first call asked.
    if unsafe { PdhGetFormattedCounterArrayW(c, PDH_FMT_LARGE, &mut size, &mut count, items) } != 0 {
        return None;
    }
    let mut out = Vec::new();
    for i in 0..count as usize {
        // SAFETY: `count` items were written at the start of the buffer.
        let it = unsafe { &*items.add(i) };
        // SAFETY: each name is a NUL-terminated string inside the same buffer.
        let name = unsafe {
            let mut n = 0;
            while *it.name.add(n) != 0 {
                n += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(it.name, n))
        };
        let base = name.split('#').next().unwrap_or("");
        if it.status <= 1 && it.value >= 0 {
            out.push((base.to_string(), it.value as u64 / MB));
        }
    }
    Some(out)
}

fn each_process(mut f: impl FnMut(u32, &str)) {
    // SAFETY: snapshot handle owned below; entries are locals of the documented size.
    let Some(snap) = Owned::new(unsafe { CreateToolhelp32Snapshot(2, 0) }) else { return };
    let mut e = ProcessEntry32W { size: std::mem::size_of::<ProcessEntry32W>() as u32, usage: 0, pid: 0, heap: 0, module: 0, threads: 0, parent: 0, pri: 0, flags: 0, exe: [0; 260] };
    // SAFETY: as above.
    let mut ok = unsafe { Process32FirstW(snap.0, &mut e) } != 0;
    while ok {
        let n = e.exe.iter().position(|c| *c == 0).unwrap_or(e.exe.len());
        f(e.pid, &String::from_utf16_lossy(&e.exe[..n]));
        // SAFETY: as above.
        ok = unsafe { Process32NextW(snap.0, &mut e) } != 0;
    }
}

fn each_process_parent(mut f: impl FnMut(u32, u32)) {
    // SAFETY: as in each_process.
    let Some(snap) = Owned::new(unsafe { CreateToolhelp32Snapshot(2, 0) }) else { return };
    let mut e = ProcessEntry32W { size: std::mem::size_of::<ProcessEntry32W>() as u32, usage: 0, pid: 0, heap: 0, module: 0, threads: 0, parent: 0, pri: 0, flags: 0, exe: [0; 260] };
    let mut ok = unsafe { Process32FirstW(snap.0, &mut e) } != 0;
    while ok {
        f(e.pid, e.parent);
        ok = unsafe { Process32NextW(snap.0, &mut e) } != 0;
    }
}

/// Each process's parent (one toolhelp snapshot, read once per request): the pid that started it. ⚠️ Windows keeps a
/// dead parent's id: `admit_decide::ancestors` checks start times before trusting it.
pub fn parents() -> impl Fn(u32) -> Option<u32> {
    let mut map = std::collections::HashMap::new();
    each_process_parent(|p, pp| {
        map.insert(p, pp);
    });
    move |p| map.get(&p).copied()
}

/// The OS's own directory, asked of the OS (GetSystemWindowsDirectoryW), lower case, ending with a separator.
fn windows_dir() -> Option<String> {
    let mut b = [0u16; 520];
    // SAFETY: the buffer is a local of the size given.
    let n = unsafe { GetSystemWindowsDirectoryW(b.as_mut_ptr(), b.len() as u32) } as usize;
    (n > 0 && n < b.len()).then(|| String::from_utf16_lossy(&b[..n]).trim_end_matches('\\').to_lowercase() + "\\")
}

/// The full path of a process's program (QueryFullProcessImageNameW), lower case; None = not readable.
fn image_of(pid: u32) -> Option<String> {
    let h = Owned::new(unsafe { OpenProcess(QUERY_LIMITED, 0, pid) })?;
    let mut b = [0u16; 1024];
    let mut n = b.len() as u32;
    // SAFETY: handle owned; buffer and length are locals.
    (unsafe { QueryFullProcessImageNameW(h.0, 0, b.as_mut_ptr(), &mut n) } != 0).then(|| String::from_utf16_lossy(&b[..n as usize]).to_lowercase())
}

fn under(image: &str, dir: &str) -> bool {
    image.starts_with(dir)
}

unsafe extern "system" {
    fn GetSystemWindowsDirectoryW(buf: *mut u16, size: u32) -> u32;
    fn QueryFullProcessImageNameW(p: HANDLE, flags: u32, buf: *mut u16, size: *mut u32) -> i32;
}

fn process_private_mb(pid: u32) -> Option<u64> {
    // SAFETY: handle owned; counters a local of the size given.
    let h = Owned::new(unsafe { OpenProcess(QUERY_LIMITED, 0, pid) })?;
    let mut c = MemoryCounters { cb: std::mem::size_of::<MemoryCounters>() as u32, ..Default::default() };
    // SAFETY: as above.
    (unsafe { K32GetProcessMemoryInfo(h.0, &mut c, c.cb) } != 0).then(|| c.private as u64 / MB)
}

/// A ledger entry's LIFE LOCK (`admit_decide::entry_alive`) is held by the JOB ITSELF, never by its owner: the entry
/// is opened with DELETE access sharing READ only, and that handle is DUPLICATED INTO THE CHILD (our own copy
/// closed), so the kernel closes it exactly when the child exits, crash included. Two effects, both the kernel's:
/// a probe asking read while refusing to share delete gets ERROR_SHARING_VIOLATION (held), and NO other process can
/// delete the entry while the job lives, whatever it believes (a reader built before the lock included).
/// 🛑 Never held by the owner (the `Hold`): a caller keeps its Hold after the child exits (peak read, wait) and
/// the room the child gave back would stay counted (2026-12-17, door case: a rank-0 job got fewer cores).
/// Nothing to prepare before the spawn on Windows (the Unix side needs it: an inherited descriptor).
pub struct Life;

const ENTRY_READ: u32 = 0x8000_0000; // GENERIC_READ
const ENTRY_DELETE: u32 = 0x0001_0000; // DELETE
const ENTRY_SHARE_READ: u32 = 0x1; // FILE_SHARE_READ
const ENTRY_SHARE_WRITE: u32 = 0x2; // FILE_SHARE_WRITE
const ERROR_SHARING_VIOLATION: i32 = 32;

pub fn life_before(_dir: &Path, _cmd: &mut Command) -> Life {
    Life
}

/// Writes the entry, then hands its life lock to the child. A lock that cannot be handed leaves the entry judged by
/// its pid, as before the lock (never a job refused for it).
pub fn write_entry_alive(_life: Life, entry: &Path, line: &str, child: &Child) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::IntoRawHandle;
    crate::write_entry(entry, line)?;
    let Ok(f) = std::fs::OpenOptions::new().access_mode(ENTRY_READ | ENTRY_DELETE).share_mode(ENTRY_SHARE_READ).open(entry) else { return Ok(()) };
    let ours = Owned(f.into_raw_handle() as HANDLE);
    let mut theirs: HANDLE = std::ptr::null_mut();
    // SAFETY: our handle is live; the child's process handle is ours (std created it, full access); the copy lands
    // in the child's table and is closed by the kernel at its exit. Ours is closed by `Owned` right after.
    unsafe { DuplicateHandle(GetCurrentProcess(), ours.0, child.as_raw_handle() as HANDLE, &mut theirs, 0, 0, DUPLICATE_SAME_ACCESS) };
    Ok(())
}

/// A life lock held by THIS process on its own file (a waiting request's claim: the asker's life is what matters):
/// read, write and delete for us, read only for others, so nobody deletes it while we live and `entry_held` sees it
/// held; the kernel closes it at our death. Let go and taken again around each rewrite (`Claim::write`).
pub fn hold_own(path: &Path) -> io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().access_mode(ENTRY_READ | ENTRY_WRITE | ENTRY_DELETE).share_mode(ENTRY_SHARE_READ).open(path)
}

const ENTRY_WRITE: u32 = 0x4000_0000; // GENERIC_WRITE

/// `Some(true)`: the entry's job holds its life lock; `Some(false)`: nobody does; `None`: unreadable here (access
/// refused, file gone). Plain readers (`fs::read_to_string` shares delete) never collide with the lock.
pub fn entry_held(path: &Path) -> Option<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new().access_mode(ENTRY_READ).share_mode(ENTRY_SHARE_READ | ENTRY_SHARE_WRITE).open(path) {
        Ok(_) => Some(false),
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => Some(true),
        Err(_) => None,
    }
}

/// Creation time (100 ns since 1601) of a live process: with the pid, its identity. A process REFUSED to this
/// reader (the admin door's, elevated under another logon) is read in the OS's process list instead.
pub fn start_time(pid: u32) -> Option<u64> {
    match open_limited(pid) {
        Ok(h) => times_of(&h),
        Err(true) => listed_start(pid),
        Err(false) => None,
    }
}

pub fn alive(pid: u32, start: u64) -> bool {
    let opened = match open_limited(pid) {
        Ok(h) => {
            let mut code = 0u32;
            // SAFETY: handle owned; the exit code is a local.
            let running = unsafe { GetExitCodeProcess(h.0, &mut code) } != 0 && code == STILL_ACTIVE;
            if running { admit_decide::Opened::Running(times_of(&h)) } else { admit_decide::Opened::Exited }
        }
        Err(true) => admit_decide::Opened::Denied,
        Err(false) => admit_decide::Opened::Gone,
    };
    let listed = (opened == admit_decide::Opened::Denied).then(|| listed_start(pid)).flatten();
    admit_decide::same_process(opened, listed, start)
}

/// OpenProcess for the limited query; `Err(true)` = the process is there but refused to this reader
/// (ERROR_ACCESS_DENIED), `Err(false)` = not there (or any other failure).
fn open_limited(pid: u32) -> Result<Owned, bool> {
    // SAFETY: plain call; the handle is owned at once.
    Owned::new(unsafe { OpenProcess(QUERY_LIMITED, 0, pid) }).ok_or_else(|| unsafe { GetLastError() } == ERROR_ACCESS_DENIED)
}

fn times_of(h: &Owned) -> Option<u64> {
    let (mut c, mut e, mut k, mut u) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: handle owned; the four times are locals.
    (unsafe { GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u) } != 0).then_some(c)
}

/// The creation time of `pid` read WITHOUT opening it: the OS's process list (NtQuerySystemInformation, class 5
/// SystemProcessInformation), the one source that names every process to every reader (Task Manager's). None =
/// the list unreadable or the pid not in it. Read only for a process REFUSED to this reader.
pub fn listed_start(pid: u32) -> Option<u64> {
    const PROCESS_LIST: u32 = 5;
    const LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
    // Record layout (winternl.h SYSTEM_PROCESS_INFORMATION): next offset u32 at 0, CreateTime at 32, ImageName
    // (UNICODE_STRING: 2 u16 + a pointer) at 56, BasePriority (i32) after it, UniqueProcessId (a HANDLE) aligned.
    let p = std::mem::size_of::<usize>();
    let id_at = (56 + 2 * p + 4).div_ceil(p) * p;
    let mut len = 1u32 << 20;
    for _ in 0..4 {
        let mut buf = vec![0u64; len as usize / 8];
        let mut ret = 0u32;
        // SAFETY: the buffer is a local of the length given; the OS writes at most that.
        let status = unsafe { NtQuerySystemInformation(PROCESS_LIST, buf.as_mut_ptr().cast(), len, &mut ret) };
        if status == LENGTH_MISMATCH {
            len = ret.max(len).saturating_add(1 << 16);
            continue;
        }
        if status < 0 {
            return None;
        }
        // SAFETY: the OS filled `ret` bytes of the buffer with records; read as bytes, each field bound-checked.
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), (ret as usize).min(buf.len() * 8)) };
        let field = |at: usize, n: usize| bytes.get(at..at + n).map(|b| b.iter().rev().fold(0u64, |v, x| (v << 8) | u64::from(*x)));
        let mut at = 0usize;
        loop {
            let id = field(at + id_at, p)?;
            if id == u64::from(pid) {
                return field(at + 32, 8);
            }
            let next = field(at, 4)? as usize;
            if next == 0 {
                return None;
            }
            at += next;
        }
    }
    None
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(class: u32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
}

/// The memory of systemd units of ONE WSL distribution (`Request::wsl_unit`): each cgroup's `memory.current`, all
/// in ONE `wsl.exe -d <distro> -u root -e head -v -n 1 <file>...` (`admit_decide::wsl_reads` groups them: one start
/// per distribution, never per job, since this runs under the machine lock). Each name is ONE argument, validated by
/// `admit_decide::parse_wsl_unit`; never a shell. Blocks parsed by file name (`parse_head_blocks`): a missing file
/// leaves its unit out (counted whole), never shifts a value. Time declared: wsl.exe answers in about 0.2 s, and a
/// WSL that does not answer is undecidable from here (alive or frozen) ⇒ 5 s, then nothing = all counted whole.
/// Returns head's whole text (memory AND processor files of every unit, one start): the caller parses it.
pub fn wsl_head(distro: &str, files: &[String]) -> String {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(mut child) = Command::new("wsl.exe")
        .args(["-d", distro, "-u", "root", "-e", "head", "-v", "-n", "1"])
        .args(files)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return String::new();
    };
    let Some(mut out) = child.stdout.take() else { return String::new() };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = io::Read::read_to_string(&mut out, &mut s);
        let _ = tx.send(s);
    });
    let text = match rx.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(t) => t,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return String::new();
        }
    };
    // A missing file makes head exit non-zero while the others are printed: the blocks decide, not the code.
    let _ = child.wait();
    text
}

/// A ledger job's processor time (user + kernel, every process it ever held), ms: the kernel's own count of the
/// job object (`key` = its name). Never a name list, never a sampled guess. Unreadable = `None` (never idle).
pub fn job_cpu_ms(_pid: u32, key: Option<&str>) -> Option<u64> {
    let name = wide(OsStr::new(key?));
    // SAFETY: handle owned; the accounting block is a local buffer of the size given (48 bytes, 6 x i64).
    let job = Owned::new(unsafe { OpenJobObjectW(JOB_QUERY, 0, name.as_ptr()) })?;
    let mut info = [0i64; 6];
    let mut ret = 0u32;
    let ok = unsafe { QueryInformationJobObject(job.0, BASIC_ACCOUNTING_CLASS, info.as_mut_ptr().cast(), std::mem::size_of_val(&info) as u32, &mut ret) } != 0;
    if !ok {
        return None;
    }
    let ticks = u64::try_from(info[0]).ok()?.saturating_add(u64::try_from(info[1]).ok()?);
    Some(ticks / 10_000)
}

/// What a ledger job holds: the private commit of every process in its job object (`key` = its name).
pub fn job_used_mb(_pid: u32, key: Option<&str>) -> Option<u64> {
    let name = wide(OsStr::new(key?));
    // SAFETY: handle owned; the id list is a local buffer of the size given.
    let job = Owned::new(unsafe { OpenJobObjectW(JOB_QUERY, 0, name.as_ptr()) })?;
    let mut buf = vec![0usize; 2 + 1024];
    let mut ret = 0u32;
    let ok = unsafe { QueryInformationJobObject(job.0, PROCESS_ID_LIST_CLASS, buf.as_mut_ptr().cast(), (buf.len() * std::mem::size_of::<usize>()) as u32, &mut ret) } != 0;
    if !ok {
        return None;
    }
    // Layout: two u32 counts (one usize on 64-bit), then the ids as usize.
    let listed = (buf[0] >> 32) as usize;
    let mut total = 0u64;
    for id in buf.iter().skip(1).take(listed.min(1024)) {
        total += process_private_mb(*id as u32)?;
    }
    Some(total)
}

/// The machine lock: a Global named mutex derived from the ledger folder (two ledgers never share it).
pub struct MachineLock(Owned);

impl MachineLock {
    pub fn take(dir: &Path) -> Result<MachineLock, String> {
        let name = wide(OsStr::new(&lock_name(dir)));
        // 🛑 ONE LOCK FOR EVERY ACCOUNT OF THE MACHINE (2026-12-19): CreateMutexW asks MUTEX_ALL_ACCESS and, with no
        // attributes, the mutex gets the DEFAULT DACL of its creator's token. An admit started ELEVATED (admin task)
        // created it for administrators only: every plain admit that came while it lived failed « machine lock » (code 4,
        // every waiting build of the PC refused; measured: same ledger under another lock name = no failure). So the
        // mutex is created with an explicit descriptor (LOCK_SDDL: any signed-in user may wait on it and release it) and
        // opened asking only what the door uses (LOCK_ACCESS), which no creator can refuse. NEVER back to CreateMutexW
        // nor a NULL descriptor. The Unix twin: `.lock` set 0666. Test `the_machine_lock_opens_to_every_signed_in_user`.
        let sddl = wide(OsStr::new(LOCK_SDDL));
        let mut sd: *mut c_void = std::ptr::null_mut();
        // SAFETY: a NUL-terminated SDDL; the descriptor is freed by LocalFree below, after the create that copies it.
        if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut sd, std::ptr::null_mut()) } == 0 {
            return Err(format!("lock descriptor: {}", io::Error::last_os_error()));
        }
        let mut attr = SecurityAttributes { length: std::mem::size_of::<SecurityAttributes>() as u32, descriptor: sd, inherit: 0 };
        // SAFETY: handle owned; name NUL-terminated; `attr` and its descriptor live across the call.
        let raw = unsafe { CreateMutexExW(&mut attr, name.as_ptr(), 0, LOCK_ACCESS) };
        let made = io::Error::last_os_error();
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW, freed once.
        unsafe { LocalFree(sd) };
        let m = Owned::new(raw).ok_or_else(|| made.to_string())?;
        // SAFETY: a live mutex handle. An abandoned mutex (holder died) is ours, its decision never happened.
        match unsafe { WaitForSingleObject(m.0, INFINITE) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(MachineLock(m)),
            _ => Err(io::Error::last_os_error().to_string()),
        }
    }
}

/// The kernel name of the machine lock of the ledger `dir` (FNV-1a of its lowercased path: two ledgers never share it).
fn lock_name(dir: &Path) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in dir.to_string_lossy().to_lowercase().bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("Global\\admit-{h:016x}")
}

impl Drop for MachineLock {
    fn drop(&mut self) {
        // SAFETY: we own the mutex (taken in `take`).
        unsafe { ReleaseMutex((self.0).0) };
    }
}

/// The job object holding a running job; closing it ends the tree (KILL_ON_JOB_CLOSE).
pub struct Kernel(Owned);

impl Kernel {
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
}

pub struct Plan;

pub fn command(_req: &crate::Request, program: &OsStr) -> (Command, Plan) {
    (Command::new(program), Plan)
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

pub fn spawn(mut cmd: Command, _plan: Plan, req: &crate::Request) -> Result<(Child, Kernel, String, bool), String> {
    // SAFETY: plain value.
    let me = unsafe { GetCurrentProcessId() };
    let (job, key) = fresh_job((0..64).map(|_| format!("Global\\admit-job-{me}-{}", COUNTER.fetch_add(1, Ordering::Relaxed))))?;
    let mut lim = ExtendedLimit::default();
    lim.basic.flags = LIMIT_JOB_MEMORY | LIMIT_KILL_ON_JOB_CLOSE | LIMIT_PRIORITY_CLASS;
    lim.basic.priority = admit_decide::cores::windows_priority_class(req.priority);
    lim.job_memory = (req.max_mb.saturating_mul(MB)).min(usize::MAX as u64) as usize;
    // SAFETY: `lim` is a local of the documented size for class 9.
    if unsafe { SetInformationJobObject(job.0, EXTENDED_LIMIT_CLASS, (&lim as *const ExtendedLimit).cast(), std::mem::size_of::<ExtendedLimit>() as u32) } == 0 {
        return Err(format!("job memory limit: {}", io::Error::last_os_error()));
    }
    cmd.creation_flags(req.windows_creation_flags | CREATE_SUSPENDED);
    let mut child = cmd.spawn().map_err(|e| format!("start: {e}"))?;
    let ph = child.as_raw_handle() as HANDLE;
    // SAFETY: the child's own handle, alive while `child` is.
    if unsafe { AssignProcessToJobObject(job.0, ph) } == 0 {
        let e = io::Error::last_os_error();
        // SAFETY: as above; a child we cannot cap never runs.
        unsafe { TerminateProcess(ph, 1) };
        let _ = child.wait();
        return Err(format!("job assignment into {key}: {e}"));
    }
    resume_threads(child.id());
    Ok((child, Kernel(job), key, true))
}

/// The first of `names` that names NO existing job, created now. 🛑 CreateJobObjectW OPENS a job that already
/// has the name (documented: ERROR_ALREADY_EXISTS, handle to the existing object): a job left by an earlier admit
/// whose pid Windows reused, or anyone's. Adopting it would put the child under another job's limits, or fail its
/// assignment (17/12/2026, a bench VM copy: « job assignment: access denied (os error 5) », QEMU never started).
fn fresh_job(names: impl Iterator<Item = String>) -> Result<(Owned, String), String> {
    const ERROR_ALREADY_EXISTS: u32 = 183;
    for key in names {
        let wkey = wide(OsStr::new(&key));
        // SAFETY: handle owned; name NUL-terminated.
        let job = Owned::new(unsafe { CreateJobObjectW(std::ptr::null_mut(), wkey.as_ptr()) }).ok_or_else(|| format!("job object {key}: {}", io::Error::last_os_error()))?;
        // SAFETY: plain call, read right after CreateJobObjectW on this thread.
        if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
            return Ok((job, key));
        }
    }
    Err("job object: every name tried already exists".into())
}

/// Resumes every thread of `pid` (a suspended child has one).
fn resume_threads(pid: u32) {
    // SAFETY: snapshot and thread handles owned; entries are locals of the documented size.
    let Some(snap) = Owned::new(unsafe { CreateToolhelp32Snapshot(4, 0) }) else { return };
    let mut e = ThreadEntry32 { size: std::mem::size_of::<ThreadEntry32>() as u32, usage: 0, tid: 0, owner: 0, base_pri: 0, delta_pri: 0, flags: 0 };
    let mut ok = unsafe { Thread32First(snap.0, &mut e) } != 0;
    while ok {
        if e.owner == pid
            && let Some(t) = Owned::new(unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, e.tid) })
        {
            unsafe { ResumeThread(t.0) };
        }
        ok = unsafe { Thread32Next(snap.0, &mut e) } != 0;
    }
}

/// Blocks until one of `pids` exits (the kernel signals the process handle). At most 64 at once (the
/// The ledger folder watched for a change (an entry or a claim created, removed, renamed). 🛑 MUST be created
/// UNDER the machine lock, after this request's own writes and before the lock is dropped: a change made between
/// the decision and the wait is then still seen (registered first, signalled later), never missed.
pub struct LedgerWatch(HANDLE);
impl LedgerWatch {
    pub fn new(dir: &Path) -> Option<LedgerWatch> {
        const FILE_NAME: u32 = 0x1;
        let w = wide(dir.as_os_str());
        // SAFETY: a NUL-terminated path; the handle is closed by FindCloseChangeNotification in Drop.
        let h = unsafe { FindFirstChangeNotificationW(w.as_ptr(), 0, FILE_NAME) };
        (!h.is_null() && h != INVALID).then_some(LedgerWatch(h))
    }
}
impl Drop for LedgerWatch {
    fn drop(&mut self) {
        // SAFETY: a change handle this module opened, closed exactly once by its own call.
        unsafe { FindCloseChangeNotification(self.0) };
    }
}

/// Is a pid whose OpenProcess failed with `err` gone? Yes for every failure but access denied (5): a LIVE process
/// this reader may not open (a SYSTEM pool), waited for through the ledger, never taken for gone (the caller would
/// spin). Measured 19/12/2026: an exited pid answers 6 here and 87 to a script, so no single code means gone.
fn gone_on_open_error(err: u32) -> bool {
    const ERROR_ACCESS_DENIED: u32 = 5;
    err != ERROR_ACCESS_DENIED
}

/// Blocks until one of `pids` exits OR the ledger changes (`watch`): a waiting request is woken both by a job's
/// end and by a claim that goes away (the more important request started or gave up), the kernel wakes us
/// (WaitForMultipleObjects), never a timer. 08/12/2026: with only a claim in the way and no job to wait for, the
/// request was REFUSED at once instead of waiting (relay test red on macOS). Nothing to wait for = Ok (re-decide).
/// `recheck`: memory held OUTSIDE the door, also back after this long (`OUTSIDE_RECHECK`: why).
pub fn wait_any_exit(pids: &[u32], watch: Option<&LedgerWatch>, recheck: Option<std::time::Duration>) -> Result<(), String> {
    // 🛑 A pid already GONE is the very end this waits for (19/12/2026, CI door case 12 hung on Linux, same shape
    //    here): dropped in silence, the wait would sleep on a ledger nobody changes again. Gone ⇒ back now, the caller
    //    re-decides. The error is NOT one code: a script saw 87 for an exited pid, this very call saw 6 (measured
    //    19/12, CI windows-latest red when only 87 was taken). So every failure is gone EXCEPT access denied (5): a
    //    LIVE process we may not open (a SYSTEM pool), never taken for gone (the caller would spin on it).
    let mut hs: Vec<Owned> = Vec::with_capacity(pids.len().min(63));
    for p in pids.iter().take(63) {
        // SAFETY: plain call; the error is read at once, before anything else can overwrite it.
        let opened = Owned::new(unsafe { OpenProcess(SYNCHRONIZE, 0, *p) });
        let err = unsafe { GetLastError() };
        match opened {
            Some(h) => hs.push(h),
            None if gone_on_open_error(err) => return Ok(()),
            None => {}
        }
    }
    let mut raw: Vec<HANDLE> = hs.iter().map(|h| h.0).collect();
    if let Some(w) = watch {
        raw.push(w.0);
    }
    let ms = recheck.map_or(INFINITE, |d| d.as_millis().min(u128::from(INFINITE - 1)) as u32);
    if raw.is_empty() {
        if let Some(d) = recheck {
            std::thread::sleep(d);
        }
        return Ok(());
    }
    // SAFETY: live handles, count given.
    let r = unsafe { WaitForMultipleObjects(raw.len() as u32, raw.as_ptr(), 0, ms) };
    if r < raw.len() as u32 || r == WAIT_TIMEOUT { Ok(()) } else { Err(io::Error::last_os_error().to_string()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 19/12/2026: windows-latest hung when only 87 meant gone (this call answered 6). Access denied stays alive.
    #[test]
    fn every_open_failure_but_access_denied_is_a_gone_pid() {
        assert!(gone_on_open_error(6) && gone_on_open_error(87));
        assert!(!gone_on_open_error(5));
    }

    /// 07/12/2026: a pool the door reserves runs as SYSTEM, OpenProcess is refused (error 5) and its whole cap
    /// was counted on top of what it held, so every request was refused and no reserve was ever written. The
    /// System process (pid 4) is never openable without privileges: its private commit must still be read.
    #[test]
    fn a_process_no_handle_opens_is_still_read() {
        let seen = processes_named("System");
        assert!(!seen.is_empty(), "the System process was not even listed");
        assert!(seen.iter().all(Option::is_some), "a present process read as unknown: its whole cap would be reserved again: {seen:?}");
    }

    /// 17/12/2026: CreateJobObjectW opens a job that already has the name; a child assigned into a job of another
    /// admit (pid reused) was refused « access denied ». A name already taken is passed over, never adopted.
    /// 2026-12-19: an admit started elevated created the machine lock with its token's default DACL (administrators
    /// only); every plain admit then failed « machine lock » and each waiting build of the PC died with code 4. The
    /// kernel object itself is read: its DACL MUST let any signed-in user wait on it and release it.
    #[test]
    fn the_machine_lock_opens_to_every_signed_in_user() {
        let dir = std::env::temp_dir().join(format!("admit-lock-dacl-{}", std::process::id()));
        let _lock = MachineLock::take(&dir).expect("the machine lock was refused");
        // The door's handle may only wait and release (LOCK_ACCESS): the creator, owner, reads the DACL by a 2nd one.
        let name = wide(OsStr::new(&lock_name(&dir)));
        // SAFETY: NUL-terminated name; READ_CONTROL (0x20000), the owner's implicit right; handle owned.
        let read = Owned::new(unsafe { OpenMutexW(0x0002_0000, 0, name.as_ptr()) }).expect("the lock's owner cannot read its DACL");
        let mut sd: *mut c_void = std::ptr::null_mut();
        // SAFETY: a live handle we own; SE_KERNEL_OBJECT (6), DACL_SECURITY_INFORMATION (4); freed by LocalFree.
        let r = unsafe { GetSecurityInfo(read.0, 6, 4, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), &mut sd) };
        assert_eq!(r, 0, "the lock's DACL is unreadable");
        let mut text: *mut u16 = std::ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: `sd` is a descriptor GetSecurityInfo returned; `text` freed by LocalFree.
        assert_ne!(unsafe { ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, 1, 4, &mut text, &mut len) }, 0);
        // SAFETY: `len` UTF-16 units written by the call above.
        let dacl = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len as usize) });
        unsafe { LocalFree(text.cast()) };
        unsafe { LocalFree(sd) };
        assert!(dacl.contains("(A;;0x100001;;;AU)"), "a plain user cannot take a lock an elevated admit created: {dacl}");
    }

    #[test]
    fn a_job_name_already_taken_is_never_adopted() {
        let me = std::process::id();
        let taken = format!("Local\\admit-test-taken-{me}");
        let free = format!("Local\\admit-test-free-{me}");
        let (_held, k) = fresh_job([taken.clone()].into_iter()).expect("the first name was free");
        assert_eq!(k, taken);
        let (_job, k) = fresh_job([taken.clone(), free.clone()].into_iter()).expect("a free name was offered");
        assert_eq!(k, free, "the job already named {taken} was adopted");
        assert!(fresh_job([taken].into_iter()).is_err(), "only taken names, yet a job was given");
    }
}

// ---------------------------------------------------------------- Boxes (DESIGN.md sections 3 and 4)
// The sentinel runs IN the user's session (a logon task, restarted by the Task Scheduler on failure): there it
// sees the shell window and holds the user's processes; session 0 (services, drivers) is the system's reserve.

#[repr(C)]
struct CompletionPortInfo {
    key: *mut c_void,
    port: HANDLE,
}

#[repr(C)]
struct SidAndAttributes {
    sid: *mut c_void,
    attributes: u32,
}

unsafe extern "system" {
    fn CreateIoCompletionPort(file: HANDLE, existing: HANDLE, key: usize, threads: u32) -> HANDLE;
    fn GetQueuedCompletionStatus(port: HANDLE, bytes: *mut u32, key: *mut usize, overlapped: *mut *mut c_void, ms: u32) -> i32;
    fn CreateMemoryResourceNotification(kind: i32) -> HANDLE;
    fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
    fn GetCurrentProcess() -> HANDLE;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(p: HANDLE, access: u32, token: *mut HANDLE) -> i32;
    fn GetTokenInformation(t: HANDLE, class: i32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
    fn EqualSid(a: *mut c_void, b: *mut c_void) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl: *const u16, revision: u32, sd: *mut *mut c_void, len: *mut u32) -> i32;
    // Read back only by the test that checks the lock's DACL: outside tests they would be dead code, and the
    // public CI builds with `-D warnings` (2026-12-19: Windows job red on exactly these two).
    #[cfg(test)]
    fn GetSecurityInfo(h: HANDLE, kind: i32, what: u32, owner: *mut c_void, group: *mut c_void, dacl: *mut c_void, sacl: *mut c_void, sd: *mut *mut c_void) -> u32;
    #[cfg(test)]
    fn ConvertSecurityDescriptorToStringSecurityDescriptorW(sd: *mut c_void, revision: u32, what: u32, sddl: *mut *mut u16, len: *mut u32) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetShellWindow() -> HANDLE;
    fn GetWindowThreadProcessId(w: HANDLE, pid: *mut u32) -> u32;
}

#[repr(C)]
#[derive(Default)]
struct PowerStatus {
    ac: u8,
    battery_flag: u8,
    percent: u8,
    saver: u8,
    life: u32,
    full: u32,
}

unsafe extern "system" {
    fn GetSystemPowerStatus(s: *mut PowerStatus) -> i32;
}

const ASSOCIATE_COMPLETION_PORT_CLASS: i32 = 7;
const MSG_NEW_PROCESS: u32 = 6;
const SET_QUOTA_TERMINATE: u32 = 0x0100 | 0x0001;
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_USER_CLASS: i32 = 1;
const WAIT_TIMEOUT: u32 = 0x102;

/// RAM, swap (page file beyond RAM) and what is left, MB: what the planner needs about the machine.
pub fn machine_memory() -> Option<(u64, u64, u64)> {
    let mut m = MemoryStatusEx { length: std::mem::size_of::<MemoryStatusEx>() as u32, load: 0, total_phys: 0, avail_phys: 0, total_page_file: 0, avail_page_file: 0, total_virtual: 0, avail_virtual: 0, avail_extended: 0 };
    // SAFETY: `m` is a local of the documented size, `length` set as required.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return None;
    }
    Some((m.total_phys / MB, m.total_page_file.saturating_sub(m.total_phys) / MB, m.avail_page_file.min(m.avail_phys) / MB))
}

/// A battery is present (`battery_flag` 128 = no system battery, 255 = unknown).
pub fn has_battery() -> bool {
    let mut st = PowerStatus::default();
    // SAFETY: a local of the documented size.
    (unsafe { GetSystemPowerStatus(&mut st) } != 0) && st.battery_flag != 128 && st.battery_flag != 255
}

/// The desktop shell's process, as the OS names it (`GetShellWindow`): never a program name.
pub fn shell_pid() -> Option<u32> {
    // SAFETY: user32 calls on this session's desktop; the pid is a local.
    let w = unsafe { GetShellWindow() };
    if w.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(w, &mut pid) };
    (pid != 0).then_some(pid)
}

fn token_user_matches(p: HANDLE, mine: &[u8]) -> bool {
    let mut t: HANDLE = std::ptr::null_mut();
    // SAFETY: token handle owned below; the buffer is a local Vec of the length given.
    if unsafe { OpenProcessToken(p, TOKEN_QUERY, &mut t) } == 0 {
        return false;
    }
    let Some(t) = Owned::new(t) else { return false };
    let mut buf = vec![0u8; 256];
    let mut len = 0u32;
    if unsafe { GetTokenInformation(t.0, TOKEN_USER_CLASS, buf.as_mut_ptr().cast(), buf.len() as u32, &mut len) } == 0 {
        return false;
    }
    let mut me = mine.to_vec();
    let a = buf.as_mut_ptr().cast::<SidAndAttributes>();
    let b = me.as_mut_ptr().cast::<SidAndAttributes>();
    // SAFETY: both buffers hold a TOKEN_USER written by GetTokenInformation (its SID points inside the buffer).
    unsafe { EqualSid((*a).sid, (*b).sid) != 0 }
}

fn my_token_user() -> Option<Vec<u8>> {
    let mut t: HANDLE = std::ptr::null_mut();
    // SAFETY: as in token_user_matches, on this process.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t) } == 0 {
        return None;
    }
    let t = Owned::new(t)?;
    let mut buf = vec![0u8; 256];
    let mut len = 0u32;
    (unsafe { GetTokenInformation(t.0, TOKEN_USER_CLASS, buf.as_mut_ptr().cast(), buf.len() as u32, &mut len) } != 0).then_some(buf)
}

/// The applications box of one session (DESIGN.md section 3): the user's processes held under ONE total cap,
/// with an uncapped WATCH job holding the shell, whose completion port names every process born in the shell's
/// tree so it is boxed the moment the kernel reports it. The shell itself is never boxed: a full box never
/// freezes the screen. 🛑 No KILL_ON_JOB_CLOSE: the sentinel dying must never kill the user's programs; every
/// job is named, a restarted sentinel reopens them.
///
/// ⚠️ ONE BOX PER FAMILY, NEVER ONE JOB FOR ALL. Microsoft's rule (AssignProcessToJobObject): a process already
/// in a job only joins a job that is empty or inside its own hierarchy. Measured on a real desktop: the
/// terminal, the AI client and the browser were each already in a job of their own, one job held 3 processes
/// (68 MB) of ~8 GB of applications. So a program in a foreign job gets a box nested in ITS job (created empty,
/// it nests there), and programs in no job (or in the watch job) share the boxes that are ours. The boxes share
/// one total (`plan::split_caps`): any one family may take all the free room, the kernel warns halfway
/// (notification limit on the port) and the room is split again; a family whose programs all exited is dropped.
/// The door's own jobs (`admit run`, already under a kernel ceiling the door promised) are never boxed again and
/// their promise is kept out of the room. 🛑 A program in no job NEVER joins a box nested in a foreign job: it would become
/// part of that program's job (and die with it if that job kills on close).
pub struct AppsBox {
    name: String,
    watch: Owned,
    port: Owned,
    total_mb: AtomicU64,
    boxes: Mutex<Vec<Family>>,
    door: Mutex<Vec<Owned>>,
    promised_mb: AtomicU64,
    /// Never boxed: the watched shell and the sentinel itself. ⚠️ Attack measured on a real desktop: putting the
    /// shell in the watch job makes the kernel REPORT it as a new process on the port, and the births thread
    /// boxed the desktop. `adopt` refuses these pids; a family that already holds one is left uncapped (a
    /// process never leaves a job).
    never: Mutex<Vec<u32>>,
    /// The shell's process (PROCESS_DUP_HANDLE): it keeps a copy of every box's handle. ⚠️ Attack measured on a
    /// real desktop: a kernel object's NAME dies with its last handle, never with its processes; a restarted
    /// sentinel could no longer open its boxes, which lived on with stale caps nobody steered (the shell's
    /// own included). The shell lives as long as the session's desktop: so do the names.
    keeper: Mutex<Option<Owned>>,
    watch_new: bool,
}

struct Family {
    job: Owned,
    /// Nested in a job that is not ours: only processes of that job may join it.
    foreign: bool,
}

// SAFETY: kernel handles, valid from any thread (see Owned); the list is behind a lock.
unsafe impl Sync for AppsBox {}
unsafe impl Send for AppsBox {}

const MAX_FAMILIES: usize = 64;
const JOB_ALL_ACCESS: u32 = 0x1F_001F;
const NOTIFICATION_LIMIT_CLASS: i32 = 12;
const MSG_JOB_MEMORY_LIMIT: u32 = 10;
const MSG_NOTIFICATION_LIMIT: u32 = 11;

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

unsafe extern "system" {
    fn IsProcessInJob(p: HANDLE, job: HANDLE, result: *mut i32) -> i32;
}

const PROCESS_DUP_HANDLE: u32 = 0x0040;
const DUPLICATE_SAME_ACCESS: u32 = 0x2;

unsafe extern "system" {
    fn DuplicateHandle(src_process: HANDLE, src: HANDLE, dst_process: HANDLE, dst: *mut HANDLE, access: u32, inherit: i32, options: u32) -> i32;
}

fn in_job(process: HANDLE, job: HANDLE) -> bool {
    let mut r = 0i32;
    // SAFETY: handles valid; the result is a local.
    (unsafe { IsProcessInJob(process, job, &mut r) } != 0) && r != 0
}

/// The private memory of a job's processes, MB, and how many they are (JobObjectBasicProcessIdList, then each
/// process's counters). None = not readable (the family is kept).
fn job_private_mb(job: HANDLE) -> Option<(u64, usize)> {
    let mut buf = vec![0usize; 2 + 4096];
    let mut ret = 0u32;
    // SAFETY: a local buffer of the size given, aligned for its ULONG_PTR list.
    if unsafe { QueryInformationJobObject(job, PROCESS_ID_LIST_CLASS, buf.as_mut_ptr().cast(), (buf.len() * std::mem::size_of::<usize>()) as u32, &mut ret) } == 0 {
        return None;
    }
    // SAFETY: the header is two u32 at the start of the buffer.
    let listed = unsafe { *(buf.as_ptr().cast::<u32>()).add(1) } as usize;
    let first = 8 / std::mem::size_of::<usize>();
    let ids = &buf[first..first + listed.min(buf.len() - first)];
    Some((ids.iter().filter_map(|&pid| process_private_mb(pid as u32)).sum(), ids.len()))
}

/// Does the job hold one of `pids`?
fn job_holds_any(job: HANDLE, pids: &[u32]) -> bool {
    pids.iter().any(|&pid| {
        // SAFETY: handle owned.
        Owned::new(unsafe { OpenProcess(QUERY_LIMITED, 0, pid) }).is_some_and(|h| in_job(h.0, job))
    })
}

/// Removes a job's memory cap and warning (a family holding the shell: the screen must never wait on a box).
fn clear_job_cap(job: HANDLE) -> io::Result<()> {
    let x = ExtendedLimit::default();
    // SAFETY: a local of the documented size; no flag = no limit.
    if unsafe { SetInformationJobObject(job, EXTENDED_LIMIT_CLASS, (&x as *const ExtendedLimit).cast(), std::mem::size_of::<ExtendedLimit>() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let n = NotificationLimit { tolerance: 1, tolerance_interval: 1, ..Default::default() };
    // SAFETY: as above.
    unsafe { SetInformationJobObject(job, NOTIFICATION_LIMIT_CLASS, (&n as *const NotificationLimit).cast(), std::mem::size_of::<NotificationLimit>() as u32) };
    Ok(())
}

fn set_job_cap(job: HANDLE, cap_mb: u64, notify_mb: u64) -> io::Result<()> {
    let mut x = ExtendedLimit::default();
    x.basic.flags = LIMIT_JOB_MEMORY;
    x.job_memory = (cap_mb.max(1) * MB) as usize;
    // SAFETY: a local of the documented size.
    if unsafe { SetInformationJobObject(job, EXTENDED_LIMIT_CLASS, (&x as *const ExtendedLimit).cast(), std::mem::size_of::<ExtendedLimit>() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // The warning before the cap (Windows 8+). Lost or refused, the kernel's low-memory event still rebalances.
    let n = NotificationLimit { job_memory: notify_mb.max(1) * MB as u64, tolerance: 1, tolerance_interval: 1, flags: LIMIT_JOB_MEMORY, ..Default::default() };
    // SAFETY: a local of the documented size.
    unsafe { SetInformationJobObject(job, NOTIFICATION_LIMIT_CLASS, (&n as *const NotificationLimit).cast(), std::mem::size_of::<NotificationLimit>() as u32) };
    Ok(())
}

impl AppsBox {
    /// Creates (or reopens) the box `name` (a kernel object name: `Local\...` for this session) sharing `cap_mb`.
    pub fn open(name: &str, cap_mb: u64) -> io::Result<AppsBox> {
        let err = || io::Error::last_os_error();
        // SAFETY: named objects created here and owned.
        let watch = Owned::new(unsafe { CreateJobObjectW(std::ptr::null_mut(), wide(OsStr::new(&format!("{name}-watch"))).as_ptr()) }).ok_or_else(err)?;
        // ERROR_ALREADY_EXISTS: reopened, its name is already kept alive.
        let watch_new = io::Error::last_os_error().raw_os_error() != Some(183);
        let port = Owned::new(unsafe { CreateIoCompletionPort(INVALID, std::ptr::null_mut(), 0, 1) }).ok_or_else(err)?;
        let b = AppsBox { name: name.to_string(), watch, port, total_mb: AtomicU64::new(cap_mb), boxes: Mutex::new(Vec::new()), door: Mutex::new(Vec::new()), promised_mb: AtomicU64::new(0), never: Mutex::new(vec![std::process::id()]), keeper: Mutex::new(None), watch_new };
        // A watch job reopened from a sentinel that died may keep its old port: births are then seen at the next
        // memory event only (said, never fatal).
        if !b.listen(b.watch.0, 0) {
            eprintln!("admit: {name}: the shell's births are not reported (port already set): boxed at the next memory event");
        }
        {
            let mut boxes = b.boxes.lock().unwrap_or_else(|e| e.into_inner());
            for (kind, foreign) in [("s", false), ("f", true)] {
                for n in 0..MAX_FAMILIES {
                    // SAFETY: name NUL-terminated; the handle is owned.
                    if let Some(job) = Owned::new(unsafe { OpenJobObjectW(JOB_ALL_ACCESS, 0, wide(OsStr::new(&format!("{name}-{kind}{n}"))).as_ptr()) }) {
                        b.listen(job.0, boxes.len() + 1);
                        boxes.push(Family { job, foreign });
                    }
                }
            }
        }
        b.set_cap(cap_mb)?;
        Ok(b)
    }

    /// A copy of `job`'s handle in the shell: the box keeps its name while the desktop lives.
    fn keep_alive(&self, job: HANDLE) {
        if let Some(k) = self.keeper.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let mut out: HANDLE = std::ptr::null_mut();
            // SAFETY: both process handles valid; the copy is owned by the shell, never closed here.
            unsafe { DuplicateHandle(GetCurrentProcess(), job, k.0, &mut out, 0, 0, DUPLICATE_SAME_ACCESS) };
        }
    }

    fn listen(&self, job: HANDLE, key: usize) -> bool {
        let info = CompletionPortInfo { key: key as *mut c_void, port: self.port.0 };
        // SAFETY: a local of the documented size.
        unsafe { SetInformationJobObject(job, ASSOCIATE_COMPLETION_PORT_CLASS, (&info as *const CompletionPortInfo).cast(), std::mem::size_of::<CompletionPortInfo>() as u32) != 0 }
    }

    /// Changes the shared total live (the planner lends or takes back). Never under what a box holds: nothing is
    /// killed by this call.
    pub fn set_cap(&self, cap_mb: u64) -> io::Result<()> {
        self.total_mb.store(cap_mb, Ordering::SeqCst);
        self.rebalance()
    }

    /// The door's live jobs (`door_jobs`): never boxed again, their promise kept out of the room.
    pub fn set_door(&self, jobs: &[(Option<String>, u64)]) {
        let held: Vec<Owned> = jobs
            .iter()
            .filter_map(|(k, _)| k.as_deref())
            // SAFETY: name NUL-terminated; the handle is owned (query access only).
            .filter_map(|k| Owned::new(unsafe { OpenJobObjectW(0x0004, 0, wide(OsStr::new(k)).as_ptr()) }))
            .collect();
        *self.door.lock().unwrap_or_else(|e| e.into_inner()) = held;
        self.promised_mb.store(jobs.iter().map(|j| j.1).sum(), Ordering::SeqCst);
    }

    /// Splits the total between the families by what each holds (`plan::split_caps`), the door's promise
    /// taken off first; a family whose programs all exited is dropped.
    pub fn rebalance(&self) -> io::Result<()> {
        let mut boxes = self.boxes.lock().unwrap_or_else(|e| e.into_inner());
        let read: Vec<Option<(u64, usize)>> = boxes.iter().map(|f| job_private_mb(f.job.0)).collect();
        let mut keep = read.iter().map(|r| r.is_none_or(|(_, n)| n > 0));
        boxes.retain(|_| keep.next().unwrap_or(true));
        let uses: Vec<u64> = read.iter().filter(|r| r.is_none_or(|(_, n)| n > 0)).map(|r| r.map_or(0, |(mb, _)| mb)).collect();
        let total = self.total_mb.load(Ordering::SeqCst).saturating_sub(self.promised_mb.load(Ordering::SeqCst));
        let caps = admit_decide::plan::split_caps(total, &uses);
        let never = self.never.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut first_err = None;
        for (f, (cap, notify)) in boxes.iter().zip(caps) {
            let r = if job_holds_any(f.job.0, &never) { clear_job_cap(f.job.0) } else { set_job_cap(f.job.0, cap, notify) };
            if let Err(e) = r {
                first_err.get_or_insert(e);
            }
        }
        first_err.map_or(Ok(()), Err)
    }

    /// The most the boxes ever held together (the sum of the kernel's peaks), MB.
    pub fn peak_mb(&self) -> Option<u64> {
        let boxes = self.boxes.lock().unwrap_or_else(|e| e.into_inner());
        let mut sum = 0u64;
        for f in boxes.iter() {
            let mut x = ExtendedLimit::default();
            let mut ret = 0u32;
            // SAFETY: a local of the documented size.
            if unsafe { QueryInformationJobObject(f.job.0, EXTENDED_LIMIT_CLASS, (&mut x as *mut ExtendedLimit).cast(), std::mem::size_of::<ExtendedLimit>() as u32, &mut ret) } == 0 {
                return None;
            }
            sum += x.peak_job_memory as u64 / MB;
        }
        Some(sum)
    }

    /// Is `pid` held by one of the boxes?
    pub fn holds(&self, pid: u32) -> bool {
        // SAFETY: handle owned.
        let Some(h) = Owned::new(unsafe { OpenProcess(QUERY_LIMITED, 0, pid) }) else { return false };
        self.boxes.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|f| in_job(h.0, f.job.0))
    }

    /// Watches the tree of `pid` (the shell): every process it starts from now on is reported by `next_born`.
    /// The shell itself is never boxed (the kernel reports it on the port too).
    pub fn watch(&self, pid: u32) -> io::Result<()> {
        self.never.lock().unwrap_or_else(|e| e.into_inner()).push(pid);
        // SAFETY: handle owned (duplicate-handle access on the shell, nothing else).
        if let Some(k) = Owned::new(unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, pid) }) {
            let replaced = self.keeper.lock().unwrap_or_else(|e| e.into_inner()).replace(k).is_some();
            if self.watch_new || replaced {
                self.keep_alive(self.watch.0);
            }
            // A new shell (the desktop restarted): it keeps every box's name from now on.
            if replaced {
                for f in self.boxes.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                    self.keep_alive(f.job.0);
                }
            }
        }
        // SAFETY: handle owned; assigning only adds the process to the job.
        let h = Owned::new(unsafe { OpenProcess(SET_QUOTA_TERMINATE, 0, pid) }).ok_or_else(io::Error::last_os_error)?;
        if unsafe { AssignProcessToJobObject(self.watch.0, h.0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Puts `pid` in a box of its family (a process already boxed: nothing changes).
    pub fn adopt(&self, pid: u32) -> io::Result<()> {
        if self.never.lock().unwrap_or_else(|e| e.into_inner()).contains(&pid) {
            return Err(io::Error::other("the shell and the sentinel are never boxed"));
        }
        // SAFETY: handle owned.
        let h = Owned::new(unsafe { OpenProcess(SET_QUOTA_TERMINATE | QUERY_LIMITED, 0, pid) }).ok_or_else(io::Error::last_os_error)?;
        let created = {
            let mut boxes = self.boxes.lock().unwrap_or_else(|e| e.into_inner());
            let never_now = self.never.lock().unwrap_or_else(|e| e.into_inner()).clone();
            // A family holding the shell is uncapped: its programs are boxed again in a family nested in it.
            if boxes.iter().filter(|f| !job_holds_any(f.job.0, &never_now)).any(|f| in_job(h.0, f.job.0)) {
                return Ok(());
            }
            if self.door.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|j| in_job(h.0, j.0)) {
                return Err(io::Error::other("held by the door under its own ceiling"));
            }
            let foreign = in_job(h.0, std::ptr::null_mut()) && !in_job(h.0, self.watch.0);
            // SAFETY: handles owned; the kernel refuses a box outside the process's hierarchy, nothing else changes.
            let never = self.never.lock().unwrap_or_else(|e| e.into_inner()).clone();
            // Never into a family that holds the shell: it is uncapped.
            if boxes.iter().filter(|f| f.foreign == foreign && !job_holds_any(f.job.0, &never)).any(|f| unsafe { AssignProcessToJobObject(f.job.0, h.0) } != 0) {
                return Ok(());
            }
            if boxes.len() >= MAX_FAMILIES {
                return Err(io::Error::other(format!("{} families already boxed", MAX_FAMILIES)));
            }
            let kind = if foreign { "f" } else { "s" };
            let n = (0..MAX_FAMILIES).find(|n| {
                // SAFETY: name NUL-terminated; a probe handle, closed at once.
                Owned::new(unsafe { OpenJobObjectW(JOB_ALL_ACCESS, 0, wide(OsStr::new(&format!("{}-{kind}{n}", self.name))).as_ptr()) }).is_none()
            });
            let Some(n) = n else { return Err(io::Error::other("no free box name")) };
            // SAFETY: a named job created here and owned.
            let job = Owned::new(unsafe { CreateJobObjectW(std::ptr::null_mut(), wide(OsStr::new(&format!("{}-{kind}{n}", self.name))).as_ptr()) }).ok_or_else(io::Error::last_os_error)?;
            self.keep_alive(job.0);
            // Capped at once at what the process holds plus a little: the shared total is re-split right after.
            let holds = process_private_mb(pid).unwrap_or(0);
            set_job_cap(job.0, holds + 64, holds + 48)?;
            // SAFETY: an EMPTY job: the kernel nests it in the process's own job.
            if unsafe { AssignProcessToJobObject(job.0, h.0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            self.listen(job.0, boxes.len() + 1);
            boxes.push(Family { job, foreign });
            true
        };
        if created {
            self.rebalance()?;
        }
        Ok(())
    }

    /// The next process born in a watched tree; `None` after `ms` milliseconds without one (`u32::MAX` = wait
    /// as long as it takes: the kernel wakes this, never a timer). A box near or at its cap on the way: the free
    /// room is split again before going on.
    pub fn next_born(&self, ms: u32) -> Option<u32> {
        loop {
            let (mut msg, mut key, mut ov) = (0u32, 0usize, std::ptr::null_mut());
            // SAFETY: the port is owned; the three outputs are locals.
            if unsafe { GetQueuedCompletionStatus(self.port.0, &mut msg, &mut key, &mut ov, ms) } == 0 {
                return None;
            }
            match msg {
                MSG_NEW_PROCESS => return Some(ov as usize as u32),
                MSG_NOTIFICATION_LIMIT | MSG_JOB_MEMORY_LIMIT if key >= 1 => {
                    let _ = self.rebalance();
                }
                _ => {}
            }
        }
    }

    /// Boxes what the user runs (`plan::boxed`: the shell's tree, and every program of the user that is not the
    /// OS's own), except `keep`. Other accounts' and other sessions' processes are never touched. Returns how
    /// many were boxed by this call or already.
    pub fn adopt_tree(&self, root: u32, keep: &[u32]) -> usize {
        let mut procs = Vec::new();
        each_process_parent(|pid, parent| procs.push((pid, parent, start_time(pid).unwrap_or(u64::MAX))));
        let os_dir = windows_dir();
        let tree = admit_decide::plan::boxed(&procs, root, |pid| os_dir.as_deref().is_none_or(|d| image_of(pid).is_none_or(|i| under(&i, d))));
        let Some(mine) = my_token_user() else { return 0 };
        let mut session = 0u32;
        // SAFETY: a local.
        if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } == 0 {
            return 0;
        }
        // Same user AND same session: another session of this user has its own sentinel and its own box.
        let here = |pid: u32| {
            let mut s = u32::MAX;
            // SAFETY: a local.
            (unsafe { ProcessIdToSessionId(pid, &mut s) } != 0) && s == session
        };
        tree.into_iter()
            .filter(|pid| !keep.contains(pid) && here(*pid))
            .filter(|pid| {
                let Some(h) = Owned::new(unsafe { OpenProcess(QUERY_LIMITED, 0, *pid) }) else { return false };
                token_user_matches(h.0, &mine) && self.adopt(*pid).is_ok()
            })
            .count()
    }

    /// Boxes every process of this session run by this user, except `keep`. 🛑 NOT for the sentinel: it boxes
    /// Windows' own pieces running as the user too (use `adopt_tree`). Kept for a machine without a shell.
    pub fn adopt_session(&self, keep: &[u32]) -> usize {
        let Some(mine) = my_token_user() else { return 0 };
        let mut session = 0u32;
        // SAFETY: a local.
        if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } == 0 {
            return 0;
        }
        let mut n = 0;
        each_process(|pid, _| {
            let mut s = u32::MAX;
            if keep.contains(&pid) || unsafe { ProcessIdToSessionId(pid, &mut s) } == 0 || s != session {
                return;
            }
            let Some(h) = Owned::new(unsafe { OpenProcess(QUERY_LIMITED, 0, pid) }) else { return };
            if token_user_matches(h.0, &mine) && self.adopt(pid).is_ok() {
                n += 1;
            }
        });
        n
    }
}

unsafe extern "system" {
    fn TerminateJobObject(j: HANDLE, code: u32) -> i32;
}

/// Stops a ledger job: its whole job object (the name the ledger keeps), else its process.
pub fn stop_job(pid: u32, key: Option<&str>) -> bool {
    const JOB_TERMINATE: u32 = 0x0008;
    if let Some(k) = key {
        // SAFETY: a handle owned below; name NUL-terminated.
        if let Some(j) = Owned::new(unsafe { OpenJobObjectW(JOB_TERMINATE, 0, wide(OsStr::new(k)).as_ptr()) }) {
            return unsafe { TerminateJobObject(j.0, 137) } != 0;
        }
    }
    let Some(h) = Owned::new(unsafe { OpenProcess(0x0001, 0, pid) }) else { return false };
    // SAFETY: handle owned.
    unsafe { TerminateProcess(h.0, 137) != 0 }
}

/// The kernel's low-memory event (`CreateMemoryResourceNotification`): signaled while memory is low, woken by
/// the kernel, never polled.
pub struct LowMemory(Owned);

impl LowMemory {
    pub fn new() -> Option<LowMemory> {
        // SAFETY: a notification handle owned below (0 = LowMemoryResourceNotification).
        Owned::new(unsafe { CreateMemoryResourceNotification(0) }).map(LowMemory)
    }

    /// The opposite event: signaled while memory is plentiful again (1 = HighMemoryResourceNotification).
    pub fn high() -> Option<LowMemory> {
        // SAFETY: as above.
        Owned::new(unsafe { CreateMemoryResourceNotification(1) }).map(LowMemory)
    }

    /// Blocks until memory is low, or `ms` passed (`u32::MAX` = no limit). `true` = low now.
    pub fn wait(&self, ms: u32) -> bool {
        // SAFETY: handle owned.
        let r = unsafe { WaitForSingleObject(self.0.0, ms) };
        r != WAIT_TIMEOUT && r == WAIT_OBJECT_0
    }
}

/// The system's part now, MB: everything committed that is NOT a process of this session run by this user
/// (services, drivers, other sessions, a VM, a RAM disk). The planner adds a quarter (`system_reserve_mb`).
pub fn system_now_mb() -> Option<u64> {
    let mut m = MemoryStatusEx { length: std::mem::size_of::<MemoryStatusEx>() as u32, load: 0, total_phys: 0, avail_phys: 0, total_page_file: 0, avail_page_file: 0, total_virtual: 0, avail_virtual: 0, avail_extended: 0 };
    // SAFETY: a local of the documented size.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return None;
    }
    let committed = (m.total_page_file - m.avail_page_file) / MB;
    Some(committed.saturating_sub(session_private_mb(&[])))
}

/// What this session's user processes hold now (private commit), MB.
pub fn session_now_mb() -> Option<u64> {
    Some(session_private_mb(&[]))
}

/// Private commit of this user's processes in this session, except `skip`, MB.
pub fn session_private_mb(skip: &[u32]) -> u64 {
    let Some(mine) = my_token_user() else { return 0 };
    let mut session = 0u32;
    // SAFETY: a local.
    if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } == 0 {
        return 0;
    }
    let mut sum = 0u64;
    each_process(|pid, _| {
        let mut s = u32::MAX;
        if skip.contains(&pid) || unsafe { ProcessIdToSessionId(pid, &mut s) } == 0 || s != session {
            return;
        }
        let Some(h) = Owned::new(unsafe { OpenProcess(QUERY_LIMITED, 0, pid) }) else { return };
        if !token_user_matches(h.0, &mine) {
            return;
        }
        drop(h);
        sum += process_private_mb(pid).unwrap_or(0);
    });
    sum
}

/// The shell's measured need, MB: its peak commit (the kernel's), `None` without a shell.
pub fn shell_need_mb() -> Option<u64> {
    let pid = shell_pid()?;
    // SAFETY: handle owned; counters a local of the size given.
    let h = Owned::new(unsafe { OpenProcess(QUERY_LIMITED, 0, pid) })?;
    let mut c = MemoryCounters { cb: std::mem::size_of::<MemoryCounters>() as u32, ..Default::default() };
    (unsafe { K32GetProcessMemoryInfo(h.0, &mut c, c.cb) } != 0).then(|| c.peak_pagefile as u64 / MB)
}
