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
use std::sync::atomic::{AtomicU32, Ordering};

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
    fn CloseHandle(h: HANDLE) -> i32;
    fn CreateMutexW(attr: *mut c_void, owner: i32, name: *const u16) -> HANDLE;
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
const WAIT_OBJECT_0: u32 = 0;
const WAIT_ABANDONED: u32 = 0x80;
const INFINITE: u32 = u32::MAX;
const CREATE_SUSPENDED: u32 = 0x4;
const EXTENDED_LIMIT_CLASS: i32 = 9;
const PROCESS_ID_LIST_CLASS: i32 = 3;
const LIMIT_JOB_MEMORY: u32 = 0x200;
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

/// `\Process(*)\Private Bytes` (English path, any Windows language) of every instance named `want` or
/// `want#n` (the counter's own numbering of same-named processes); `None` = the counters cannot be read.
fn pdh_private_mb(want: &str) -> Option<Vec<u64>> {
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
        let base = name.split('#').next().unwrap_or("").to_ascii_lowercase();
        if base == want && it.status <= 1 && it.value >= 0 {
            out.push(it.value as u64 / MB);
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

fn process_private_mb(pid: u32) -> Option<u64> {
    // SAFETY: handle owned; counters a local of the size given.
    let h = Owned::new(unsafe { OpenProcess(QUERY_LIMITED, 0, pid) })?;
    let mut c = MemoryCounters { cb: std::mem::size_of::<MemoryCounters>() as u32, ..Default::default() };
    // SAFETY: as above.
    (unsafe { K32GetProcessMemoryInfo(h.0, &mut c, c.cb) } != 0).then(|| c.private as u64 / MB)
}

/// Creation time (100 ns since 1601) of a live process: with the pid, its identity.
pub fn start_time(pid: u32) -> Option<u64> {
    // SAFETY: handle owned; the four times are locals.
    let h = Owned::new(unsafe { OpenProcess(QUERY_LIMITED, 0, pid) })?;
    let (mut c, mut e, mut k, mut u) = (0u64, 0u64, 0u64, 0u64);
    (unsafe { GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u) } != 0).then_some(c)
}

pub fn alive(pid: u32, start: u64) -> bool {
    // SAFETY: handle owned; the exit code is a local.
    let Some(h) = Owned::new(unsafe { OpenProcess(QUERY_LIMITED, 0, pid) }) else { return false };
    let mut code = 0u32;
    let running = unsafe { GetExitCodeProcess(h.0, &mut code) } != 0 && code == STILL_ACTIVE;
    running && start_time(pid) == Some(start)
}

/// The memory of systemd units of ONE WSL distribution (`Request::wsl_unit`): each cgroup's `memory.current`, all
/// in ONE `wsl.exe -d <distro> -u root -e head -v -n 1 <file>...` (`admit_decide::wsl_reads` groups them: one start
/// per distribution, never per job, since this runs under the machine lock). Each name is ONE argument, validated by
/// `admit_decide::parse_wsl_unit`; never a shell. Blocks parsed by file name (`parse_head_blocks`): a missing file
/// leaves its unit out (counted whole), never shifts a value. Time declared: wsl.exe answers in about 0.2 s, and a
/// WSL that does not answer is undecidable from here (alive or frozen) ⇒ 5 s, then nothing = all counted whole.
pub fn wsl_units_used_mb(distro: &str, units: &[&str]) -> Vec<(String, u64)> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let files: Vec<String> = units.iter().map(|u| admit_decide::wsl_unit_cgroup_file(u)).collect();
    let Ok(mut child) = Command::new("wsl.exe")
        .args(["-d", distro, "-u", "root", "-e", "head", "-v", "-n", "1"])
        .args(&files)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return Vec::new();
    };
    let Some(mut out) = child.stdout.take() else { return Vec::new() };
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
            return Vec::new();
        }
    };
    // A missing file makes head exit non-zero while the others are printed: the blocks decide, not the code.
    let _ = child.wait();
    admit_decide::parse_head_blocks(&text)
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
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in dir.to_string_lossy().to_lowercase().bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        let name = wide(OsStr::new(&format!("Global\\admit-{h:016x}")));
        // SAFETY: handle owned; name NUL-terminated.
        let m = Owned::new(unsafe { CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr()) }).ok_or_else(|| io::Error::last_os_error().to_string())?;
        // SAFETY: a live mutex handle. An abandoned mutex (holder died) is ours, its decision never happened.
        match unsafe { WaitForSingleObject(m.0, INFINITE) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(MachineLock(m)),
            _ => Err(io::Error::last_os_error().to_string()),
        }
    }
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
    let key = format!("Global\\admit-job-{me}-{}", COUNTER.fetch_add(1, Ordering::Relaxed));
    let wkey = wide(OsStr::new(&key));
    // SAFETY: handle owned; name NUL-terminated.
    let job = Owned::new(unsafe { CreateJobObjectW(std::ptr::null_mut(), wkey.as_ptr()) }).ok_or_else(|| format!("job object: {}", io::Error::last_os_error()))?;
    let mut lim = ExtendedLimit::default();
    lim.basic.flags = LIMIT_JOB_MEMORY | LIMIT_KILL_ON_JOB_CLOSE;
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
        return Err(format!("job assignment: {e}"));
    }
    resume_threads(child.id());
    Ok((child, Kernel(job), key, true))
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

/// Blocks until one of `pids` exits OR the ledger changes (`watch`): a waiting request is woken both by a job's
/// end and by a claim that goes away (the more important request started or gave up), the kernel wakes us
/// (WaitForMultipleObjects), never a timer. 08/12/2026: with only a claim in the way and no job to wait for, the
/// request was REFUSED at once instead of waiting (relay test red on macOS). Nothing to wait for = Ok (re-decide).
pub fn wait_any_exit(pids: &[u32], watch: Option<&LedgerWatch>) -> Result<(), String> {
    let hs: Vec<Owned> = pids.iter().take(63).filter_map(|p| Owned::new(unsafe { OpenProcess(SYNCHRONIZE, 0, *p) })).collect();
    let mut raw: Vec<HANDLE> = hs.iter().map(|h| h.0).collect();
    if let Some(w) = watch {
        raw.push(w.0);
    }
    if raw.is_empty() {
        return Ok(());
    }
    // SAFETY: live handles, count given.
    let r = unsafe { WaitForMultipleObjects(raw.len() as u32, raw.as_ptr(), 0, INFINITE) };
    if r < raw.len() as u32 { Ok(()) } else { Err(io::Error::last_os_error().to_string()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 07/12/2026: a pool the door reserves runs as SYSTEM, OpenProcess is refused (error 5) and its whole cap
    /// was counted on top of what it held, so every request was refused and no reserve was ever written. The
    /// System process (pid 4) is never openable without privileges: its private commit must still be read.
    #[test]
    fn a_process_no_handle_opens_is_still_read() {
        let seen = processes_named("System");
        assert!(!seen.is_empty(), "the System process was not even listed");
        assert!(seen.iter().all(Option::is_some), "a present process read as unknown: its whole cap would be reserved again: {seen:?}");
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

/// The applications box of one session (DESIGN.md section 3): a job with a memory cap holding the user's
/// processes, nested under an uncapped WATCH job whose completion port names every process born in the shell's
/// tree, so each is boxed the moment the kernel reports it. The shell itself stays in the watch job only: a
/// full applications box never freezes the screen. 🛑 No KILL_ON_JOB_CLOSE: the sentinel dying must never kill
/// the user's programs; the jobs are named, a restarted sentinel reopens them.
pub struct AppsBox {
    watch: Owned,
    apps: Owned,
    port: Owned,
}

// SAFETY: kernel handles, valid from any thread (see Owned).
unsafe impl Sync for AppsBox {}

impl AppsBox {
    /// Creates (or reopens) the box `name` (a kernel object name: `Local\...` for this session) capped at `cap_mb`.
    pub fn open(name: &str, cap_mb: u64) -> io::Result<AppsBox> {
        let err = || io::Error::last_os_error();
        // SAFETY: named objects created here and owned; the limit and port structures are locals of their size.
        let watch = Owned::new(unsafe { CreateJobObjectW(std::ptr::null_mut(), wide(OsStr::new(&format!("{name}-watch"))).as_ptr()) }).ok_or_else(err)?;
        let apps = Owned::new(unsafe { CreateJobObjectW(std::ptr::null_mut(), wide(OsStr::new(name)).as_ptr()) }).ok_or_else(err)?;
        let port = Owned::new(unsafe { CreateIoCompletionPort(INVALID, std::ptr::null_mut(), 0, 1) }).ok_or_else(err)?;
        let info = CompletionPortInfo { key: std::ptr::null_mut(), port: port.0 };
        if unsafe { SetInformationJobObject(watch.0, ASSOCIATE_COMPLETION_PORT_CLASS, (&info as *const CompletionPortInfo).cast(), std::mem::size_of::<CompletionPortInfo>() as u32) } == 0 {
            return Err(err());
        }
        let b = AppsBox { watch, apps, port };
        b.set_cap(cap_mb)?;
        Ok(b)
    }

    /// Changes the cap live (the planner lends or takes back). Below what the box holds, the kernel refuses
    /// new commits until it falls back under: nothing is killed by this call.
    pub fn set_cap(&self, cap_mb: u64) -> io::Result<()> {
        let mut x = ExtendedLimit::default();
        x.basic.flags = LIMIT_JOB_MEMORY;
        x.job_memory = (cap_mb.max(1) * MB) as usize;
        // SAFETY: a local of the documented size.
        if unsafe { SetInformationJobObject(self.apps.0, EXTENDED_LIMIT_CLASS, (&x as *const ExtendedLimit).cast(), std::mem::size_of::<ExtendedLimit>() as u32) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// The most the box ever held (the kernel's peak), MB.
    pub fn peak_mb(&self) -> Option<u64> {
        let mut x = ExtendedLimit::default();
        let mut ret = 0u32;
        // SAFETY: a local of the documented size.
        (unsafe { QueryInformationJobObject(self.apps.0, EXTENDED_LIMIT_CLASS, (&mut x as *mut ExtendedLimit).cast(), std::mem::size_of::<ExtendedLimit>() as u32, &mut ret) } != 0).then(|| x.peak_job_memory as u64 / MB)
    }

    fn assign(job: HANDLE, pid: u32) -> io::Result<()> {
        // SAFETY: handle owned; assigning only adds the process to the job.
        let h = Owned::new(unsafe { OpenProcess(SET_QUOTA_TERMINATE, 0, pid) }).ok_or_else(io::Error::last_os_error)?;
        if unsafe { AssignProcessToJobObject(job, h.0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Watches the tree of `pid` (the shell): every process it starts from now on is reported by `next_born`.
    pub fn watch(&self, pid: u32) -> io::Result<()> {
        Self::assign(self.watch.0, pid)
    }

    /// Puts `pid` in the applications box (a process already in it: nothing changes).
    pub fn adopt(&self, pid: u32) -> io::Result<()> {
        Self::assign(self.apps.0, pid)
    }

    /// The next process born in the watched tree; `None` after `ms` milliseconds without one (`u32::MAX` =
    /// wait as long as it takes: the kernel wakes this, never a timer).
    pub fn next_born(&self, ms: u32) -> Option<u32> {
        loop {
            let (mut msg, mut key, mut ov) = (0u32, 0usize, std::ptr::null_mut());
            // SAFETY: the port is owned; the three outputs are locals.
            if unsafe { GetQueuedCompletionStatus(self.port.0, &mut msg, &mut key, &mut ov, ms) } == 0 {
                return None;
            }
            if msg == MSG_NEW_PROCESS {
                return Some(ov as usize as u32);
            }
        }
    }

    /// Boxes every process the shell `root` started (its descendants, `plan::descendants`), except `keep`: the
    /// ones started before the sentinel. Windows' own pieces running as the user (started by services) and other
    /// accounts' processes are never touched. Returns how many were boxed.
    pub fn adopt_tree(&self, root: u32, keep: &[u32]) -> usize {
        let mut procs = Vec::new();
        each_process_parent(|pid, parent| procs.push((pid, parent, start_time(pid).unwrap_or(u64::MAX))));
        let tree = admit_decide::plan::descendants(&procs, root);
        let Some(mine) = my_token_user() else { return 0 };
        tree.into_iter()
            .filter(|pid| !keep.contains(pid))
            .filter(|pid| {
                let Some(h) = Owned::new(unsafe { OpenProcess(SET_QUOTA_TERMINATE | QUERY_LIMITED, 0, *pid) }) else { return false };
                // SAFETY: handle owned; assigning only adds the process to the job.
                token_user_matches(h.0, &mine) && unsafe { AssignProcessToJobObject(self.apps.0, h.0) } != 0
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
            let Some(h) = Owned::new(unsafe { OpenProcess(SET_QUOTA_TERMINATE | QUERY_LIMITED, 0, pid) }) else { return };
            if token_user_matches(h.0, &mine) && unsafe { AssignProcessToJobObject(self.apps.0, h.0) } != 0 {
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
