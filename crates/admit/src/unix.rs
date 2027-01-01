//! Unix: memory left (/proc/meminfo on Linux, sysctl on macOS), processes by name (/proc on Linux), the hard
//! ceiling (Linux: `systemd-run --scope -p MemoryMax=`, which EXECS the command in place: no process of its
//! own stays), the machine lock (flock on the ledger folder), waiting (Linux pidfd + poll, macOS kqueue).
//! Signatures from the Linux and Apple manual pages; every call writes only into locals of the size given.
#![allow(unsafe_code)]

mod keeper;
use std::ffi::{OsStr, c_int};
#[cfg(target_os = "macos")]
use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU32, Ordering};

unsafe extern "C" {
    fn flock(fd: c_int, op: c_int) -> c_int;
    fn kill(pid: c_int, sig: c_int) -> c_int;
    fn geteuid() -> u32;
    fn getpid() -> c_int;
}
const LOCK_SH: c_int = 1;
const LOCK_EX: c_int = 2;
const LOCK_NB: c_int = 4;
const MB_KB: u64 = 1024;

pub fn default_settings_path() -> PathBuf {
    PathBuf::from("/etc/admit.conf")
}

/// Kept across restarts (/var/tmp survives a reboot, /dev/shm does not): a learned peak is worth keeping.
pub fn default_learned_dir() -> PathBuf {
    PathBuf::from("/var/tmp/admit-learned")
}

pub fn default_ledger_dir() -> PathBuf {
    if cfg!(target_os = "linux") { PathBuf::from("/dev/shm/admit") } else { PathBuf::from("/tmp/admit") }
}

/// The ledger folder, writable by every user (sticky: nobody removes another's file except as a reader of a
/// dead entry, which the sticky bit allows only to the owner; a dead foreign entry is then skipped).
pub fn make_ledger_dir(dir: &Path) -> io::Result<()> {
    if !dir.is_dir() {
        fs::create_dir_all(dir)?;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o1777));
    }
    Ok(())
}

pub fn memory_left_mb() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        mac::available_mb()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let t = fs::read_to_string("/proc/meminfo").ok()?;
        let kb = |k: &str| t.lines().find(|l| l.starts_with(k)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok());
        let avail = kb("MemAvailable:")? / MB_KB;
        // Strict overcommit (mode 2): the commit limit is a wall too, the lower decides.
        let strict = fs::read_to_string("/proc/sys/vm/overcommit_memory").map(|m| m.trim() == "2").unwrap_or(false);
        match (strict, kb("CommitLimit:"), kb("Committed_AS:")) {
            (true, Some(l), Some(c)) => Some(avail.min(l.saturating_sub(c) / MB_KB)),
            _ => Some(avail),
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_char, c_int, c_void};
    unsafe extern "C" {
        fn sysctlbyname(name: *const c_char, oldp: *mut c_void, oldlenp: *mut usize, newp: *mut c_void, newlen: usize) -> c_int;
    }
    fn read<T: Default + Copy>(name: &std::ffi::CStr) -> Option<T> {
        let mut v = T::default();
        let mut len = std::mem::size_of::<T>();
        // SAFETY: `v` is a local of `len` bytes; the kernel writes at most `len` bytes and sets `len`.
        let ok = unsafe { sysctlbyname(name.as_ptr(), (&mut v as *mut T).cast(), &mut len, std::ptr::null_mut(), 0) } == 0;
        (ok && len == std::mem::size_of::<T>()).then_some(v)
    }
    /// `vm.swapusage` (sys/sysctl.h `struct xsw_usage`).
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct SwapUsage {
        total: u64,
        avail: u64,
        used: u64,
        pagesize: u32,
        encrypted: c_int,
    }

    /// RAM, swap and what is left, MB (`hw.memsize`, `vm.swapusage`, `available_mb`).
    pub fn machine_mb() -> Option<(u64, u64, u64)> {
        let total: u64 = read(c"hw.memsize")?;
        let swap = read::<SwapUsage>(c"vm.swapusage").map_or(0, |s| s.total / (1024 * 1024));
        Some((total / (1024 * 1024), swap, available_mb()?))
    }

    /// Physical memory times the share the kernel counts available (`kern.memorystatus_level`, 0-100, the
    /// figure macOS's own `memory_pressure` reports: free + reclaimable).
    pub fn available_mb() -> Option<u64> {
        let total: u64 = read(c"hw.memsize")?;
        let level: c_int = read(c"kern.memorystatus_level")?;
        (0..=100).contains(&level).then(|| total / (1024 * 1024) * level as u64 / 100)
    }
}

/// Resident MB of every process named `name` (Linux `/proc/<pid>/comm`). macOS: a present process cannot
/// be found by name without private interfaces: a reserve there counts whole (one `None`).
/// A WSL unit is a Windows-side notion (`Request::wsl_unit`, refused by `run` here): never measured.
pub fn wsl_head(_distro: &str, _files: &[String]) -> String {
    String::new()
}

/// A ledger job's processor time, ms: its admit scope's `cpu.stat` `usage_usec` (cgroup v2, the kernel's count of
/// every process the scope ever held). Outside an admit scope (macOS, no systemd): `None`, never called idle.
pub fn job_cpu_ms(pid: u32, _key: Option<&str>) -> Option<u64> {
    let cg = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let path = cg.lines().find_map(|l| l.strip_prefix("0::"))?.trim().to_string();
    if !path.rsplit('/').next()?.starts_with("admit-") {
        return None;
    }
    let stat = fs::read_to_string(format!("/sys/fs/cgroup{path}/cpu.stat")).ok()?;
    let us: u64 = stat.lines().find_map(|l| l.strip_prefix("usage_usec "))?.trim().parse().ok()?;
    Some(us / 1000)
}

pub fn processes_named(name: &str) -> Vec<Option<u64>> {
    if cfg!(target_os = "macos") {
        return vec![None];
    }
    let Ok(rd) = fs::read_dir("/proc") else { return vec![None] };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let f = e.file_name();
        let Some(pid) = f.to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if fs::read_to_string(format!("/proc/{pid}/comm")).map(|c| c.trim() == name).unwrap_or(false) {
            out.push(status_kb(pid, "VmRSS:").map(|k| k / MB_KB));
        }
    }
    out
}

/// Every process whose program is `name`, and the file it runs (`/proc/<pid>/exe`: the very file it started from, even
/// replaced since; opened, never resolved to a path; the program reading it needs the same account, or root).
/// macOS: empty (no process list without private interfaces).
pub fn programs_named(name: &str) -> Vec<(u32, Option<PathBuf>)> {
    let Ok(rd) = fs::read_dir("/proc") else { return Vec::new() };
    let pids = rd.flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok());
    let named = pids.filter(|pid| fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == name));
    named.map(|pid| (pid, Some(PathBuf::from(format!("/proc/{pid}/exe"))))).collect()
}

/// Resident MB of every process of the machine (Linux `/proc/<pid>/comm` + `VmRSS`), for a refusal to name who
/// holds the memory outside the door. macOS: empty (no process list without private interfaces), so a refusal
/// there names only the door's own holders.
pub fn every_process_mb() -> Vec<(String, u64)> {
    if cfg!(target_os = "macos") {
        return Vec::new();
    }
    let Ok(rd) = fs::read_dir("/proc") else { return Vec::new() };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let f = e.file_name();
        let Some(pid) = f.to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if let (Ok(c), Some(kb)) = (fs::read_to_string(format!("/proc/{pid}/comm")), status_kb(pid, "VmRSS:")) {
            out.push((c.trim().to_string(), kb / MB_KB));
        }
    }
    out
}

fn status_kb(pid: u32, key: &str) -> Option<u64> {
    let t = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    t.lines().find(|l| l.starts_with(key))?.split_whitespace().nth(1)?.parse().ok()
}

/// Start of a process (clock ticks since boot, `/proc/<pid>/stat` field 22): with the pid, its identity.
/// macOS: 0 (the pid alone; a reused pid only keeps a reservation longer, never shorter).
pub fn start_time(pid: u32) -> Option<u64> {
    if cfg!(target_os = "macos") {
        return Some(0);
    }
    let t = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name may hold spaces and parentheses: fields count from the LAST ')'.
    t[t.rfind(')')? + 2..].split_whitespace().nth(19)?.parse().ok()
}

/// 🛑 A ZOMBIE is dead: a job whose process exited but whose parent has not reaped it yet still answers signal 0
/// (kill(2)), and its pidfd / kqueue exit event has already fired. Counted alive, a request waiting for it woke and
/// slept again forever (CI 2026-12-15 to 12-17, door case 8 on Linux and macOS: « never woke at the holder's death »).
pub fn alive(pid: u32, start: u64) -> bool {
    // SAFETY: signal 0 only checks existence and permission.
    let exists = unsafe { kill(pid as c_int, 0) } == 0 || io::Error::last_os_error().raw_os_error() == Some(1);
    exists && !zombie(pid) && start_time(pid) == Some(start)
}

/// Linux: state `Z` in /proc/<pid>/stat (first field after the LAST ')'). macOS: `pbi_status == SZOMB` of
/// proc_pidinfo(PROC_PIDTBSDINFO) (libproc; struct proc_bsdinfo starts with pbi_flags, pbi_status). Unreadable =
/// not a zombie (the start time still decides).
fn zombie(pid: u32) -> bool {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn proc_pidinfo(pid: c_int, flavor: c_int, arg: u64, buffer: *mut std::ffi::c_void, size: c_int) -> c_int;
        }
        const PROC_PIDTBSDINFO: c_int = 3;
        const SZOMB: u32 = 5;
        // struct proc_bsdinfo is 136 bytes; only pbi_status (2nd u32) is read. 🛑 `arg` MUST be non-zero: XNU looks a
        // zombie up only then (proc_info.c, `findzomb`); with 0 a zombie is « no such process », counted alive.
        let mut info = [0u32; 34];
        // SAFETY: a local buffer of the size given.
        let n = unsafe { proc_pidinfo(pid as c_int, PROC_PIDTBSDINFO, 1, info.as_mut_ptr().cast(), std::mem::size_of_val(&info) as c_int) };
        return n as usize == std::mem::size_of_val(&info) && info[1] == SZOMB;
    }
    #[cfg(not(target_os = "macos"))]
    {
        fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|t| t.rfind(')').and_then(|i| t[i + 1..].trim_start().chars().next())) == Some('Z')
    }
}

/// A process's parent: Linux the 2nd field after the LAST ')' of /proc/<pid>/stat; macOS `pbi_ppid` (5th u32 of
/// struct proc_bsdinfo, proc_pidinfo PROC_PIDTBSDINFO). Read on demand along one chain.
pub fn parents() -> impl Fn(u32) -> Option<u32> {
    parent_of
}

#[cfg(target_os = "macos")]
fn parent_of(pid: u32) -> Option<u32> {
    unsafe extern "C" {
        fn proc_pidinfo(pid: c_int, flavor: c_int, arg: u64, buffer: *mut std::ffi::c_void, size: c_int) -> c_int;
    }
    let mut info = [0u32; 34];
    // SAFETY: a local buffer of the size given.
    let n = unsafe { proc_pidinfo(pid as c_int, 3, 0, info.as_mut_ptr().cast(), std::mem::size_of_val(&info) as c_int) };
    (n as usize == std::mem::size_of_val(&info)).then_some(info[4])
}

#[cfg(not(target_os = "macos"))]
fn parent_of(pid: u32) -> Option<u32> {
    let t = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    t[t.rfind(')')? + 1..].split_whitespace().nth(1)?.parse().ok()
}

/// What a ledger job holds (`admit_decide::grow::held_mb`) when it runs in an admit scope; otherwise unknown (its
/// whole ceiling counted).
pub fn job_used_mb(pid: u32, _key: Option<&str>) -> Option<u64> {
    admit_decide::grow::held_mb(&scope_text(pid, "memory.current")?, &scope_text(pid, "memory.stat")?)
}

/// What presses on its ceiling (`admit_decide::grow::pressing_mb`).
pub fn job_pressing_mb(pid: u32, _key: &str) -> Option<u64> {
    admit_decide::grow::pressing_mb(&scope_text(pid, "memory.current")?, &scope_text(pid, "memory.stat")?)
}

/// A byte count from `pid`'s admit scope (cgroup v2 file `file`), in MB.
fn scope_mb(pid: u32, file: &str) -> Option<u64> {
    Some(scope_text(pid, file)?.trim().parse::<u64>().ok()? / (1024 * 1024))
}

fn scope_text(pid: u32, file: &str) -> Option<String> {
    let cg = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let path = cg.lines().find_map(|l| l.strip_prefix("0::"))?.trim().to_string();
    // Only OUR scope: right after start the child may still sit in its parent's cgroup, whose use is not its.
    if !path.rsplit('/').next()?.starts_with("admit-") {
        return None;
    }
    fs::read_to_string(format!("/sys/fs/cgroup{path}/{file}")).ok()
}

/// The machine lock: flock on `<ledger>/.lock` (released by the kernel when the holder dies).
pub struct MachineLock(#[allow(dead_code)] File);

impl MachineLock {
    pub fn take(dir: &Path) -> Result<MachineLock, String> {
        let p = dir.join(".lock");
        let f = OpenOptions::new().create(true).truncate(false).write(true).open(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o666));
        // SAFETY: a live descriptor we own.
        if unsafe { flock(f.as_raw_fd(), LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        Ok(MachineLock(f))
    }
}

/// A ledger entry's LIFE LOCK (`admit_decide::entry_alive`) is held by the JOB ITSELF, never by its owner: a
/// provisional file `<pid>-<n>.newlife` is created and flock(LOCK_EX)ed BEFORE the spawn, its descriptor kept open
/// across exec in the child only (`pre_exec` clears close-on-exec there), then the file is written and renamed to
/// the entry (flock follows the file) and our own descriptor closed. The lock then lives exactly as long as the job's
/// processes keep it, released by the kernel at their death. 🛑 Never held by the owner (the `Hold`): a caller keeps
/// its Hold after the child exits and the room it gave back would stay counted.
pub struct Life(Option<(PathBuf, File)>);

static LIFE_N: AtomicU32 = AtomicU32::new(0);
const F_SETFD: c_int = 2;
unsafe extern "C" {
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
}

pub fn life_before(dir: &Path, cmd: &mut Command) -> Life {
    use std::os::unix::process::CommandExt;
    // SAFETY: getpid has no failure mode.
    let p = dir.join(format!("{}-{}.newlife", unsafe { getpid() }, LIFE_N.fetch_add(1, Ordering::Relaxed)));
    let Ok(f) = OpenOptions::new().create_new(true).write(true).open(&p) else { return Life(None) };
    let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o644));
    // SAFETY: a live descriptor we own.
    if unsafe { flock(f.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
        let _ = fs::remove_file(&p);
        return Life(None);
    }
    let fd = f.as_raw_fd();
    // SAFETY: runs in the child between fork and exec; fcntl is async-signal-safe and touches only that descriptor.
    unsafe {
        cmd.pre_exec(move || {
            fcntl(fd, F_SETFD, 0);
            Ok(())
        });
    }
    Life(Some((p, f)))
}

/// Windows starts the job here (`win::let_go`); a unit or a plain child already runs, in its own cgroup.
pub fn let_go(_child: &Child, _max_mb: u64) -> io::Result<()> {
    Ok(())
}

/// Writes the entry: through the locked provisional file when there is one (renamed onto the entry, the lock goes
/// with it), else as before (`write_entry`, judged by its pid). Our descriptor closes here: the child keeps its own.
pub fn write_entry_alive(life: Life, entry: &Path, line: &str, _child: &Child) -> io::Result<()> {
    let Life(Some((p, f))) = life else { return crate::write_entry(entry, line) };
    let done = fs::write(&p, line).and_then(|_| fs::rename(&p, entry));
    drop(f);
    if done.is_err() {
        let _ = fs::remove_file(&p);
        return crate::write_entry(entry, line);
    }
    Ok(())
}

/// A life lock held by THIS process on its own file (a waiting request's claim): flock(LOCK_EX), released by the
/// kernel at our death; the descriptor is close-on-exec (std). Let go and taken again around each rewrite (`Claim::write`).
pub fn hold_own(path: &Path) -> io::Result<File> {
    let f = OpenOptions::new().read(true).write(true).open(path)?;
    // SAFETY: a live descriptor we own.
    if unsafe { flock(f.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(f)
}

/// `Some(true)`: the entry's job holds its life lock; `Some(false)`: nobody does; `None`: unreadable here.
/// flock locks belong to the open file: a probe in the owner's own process still sees it held.
pub fn entry_held(path: &Path) -> Option<bool> {
    let f = File::open(path).ok()?;
    // SAFETY: a live descriptor we own; a shared lock taken here goes with `f`.
    if unsafe { flock(f.as_raw_fd(), LOCK_SH | LOCK_NB) } == 0 {
        return Some(false);
    }
    (io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock).then_some(true)
}

/// The owner's end of the job (`keeper`): dropped or gone, the job ends. The scope itself is collected by systemd.
pub struct Kernel(keeper::Owner);

impl Kernel {
    pub fn end(&self) {
        self.0.end();
    }

    /// The most the scope ever held (cgroup v2 `memory.peak`, Linux 5.19+), read while `pid` lives in it;
    /// `None` once it ended (systemd collects the scope), on macOS, or without a scope.
    pub fn peak_mb(&self, pid: u32) -> Option<u64> {
        scope_mb(pid, "memory.peak")
    }

    /// Did the scope hit its MemoryMax? cgroup v2 `memory.events`: `max` counts the times usage reached the
    /// limit, `oom_kill` the processes the kernel killed for it. Read while `pid` lives in the scope.
    pub fn hit(&self, pid: u32, _max_mb: u64) -> Option<bool> {
        let cg = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
        let path = cg.lines().find_map(|l| l.strip_prefix("0::"))?.trim().to_string();
        if !path.rsplit('/').next()?.starts_with("admit-") {
            return None;
        }
        let ev = fs::read_to_string(format!("/sys/fs/cgroup{path}/memory.events")).ok()?;
        let count = |k: &str| ev.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix(' ')?.trim().parse::<u64>().ok());
        Some(count("max")? > 0 || count("oom_kill").unwrap_or(0) > 0)
    }

    /// Raises the scope's `MemoryMax` through the manager that made it (never the cgroup file behind its back: systemd
    /// would write its own value again), then READS it: the kernel's value is the answer, `None` = unreadable.
    /// The scope's limit moves by what the ceiling gained: it may also carry file pages (`Request::file_mb`).
    pub fn raise(&self, pid: u32, key: &str, _unit: Option<(&str, &str)>, from_mb: u64, to_mb: u64) -> Option<bool> {
        let to_mb = scope_mb(pid, "memory.max")?.saturating_add(to_mb.saturating_sub(from_mb));
        let mut c = Command::new("systemctl");
        // SAFETY: a plain value.
        if unsafe { geteuid() } != 0 {
            c.arg("--user");
        }
        c.args(["set-property", "--runtime"]).arg(format!("{key}.scope")).arg(format!("MemoryMax={to_mb}M"));
        let quiet = std::process::Stdio::null;
        let _ = c.stdin(quiet()).stdout(quiet()).stderr(quiet()).status();
        scope_mb(pid, "memory.max").map(|m| m == to_mb)
    }
}

/// How the command is wrapped: the systemd unit name when a hard ceiling is placed, and the owner's end of its keeper.
pub struct Plan(Option<String>, io::Result<keeper::Owner>);

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// systemd is the init and `systemd-run` is on PATH: the scope can be made (system manager as root, the
/// user's manager otherwise).
fn systemd_run() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") || !Path::new("/run/systemd/system").is_dir() {
        return None;
    }
    std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("systemd-run")).find(|f| f.is_file()))
}

/// Where the manager that makes the scope keeps it (cgroup v2).
fn scope_folder(root: bool, slice: &str, unit: &str) -> PathBuf {
    // SAFETY: a plain value.
    let uid = unsafe { geteuid() };
    let manager = if root { String::new() } else { format!("user.slice/user-{uid}.slice/user@{uid}.service/") };
    Path::new("/sys/fs/cgroup").join(format!("{manager}{slice}/{unit}.scope"))
}

pub fn command(req: &crate::Request, program: &OsStr) -> (Command, Plan) {
    // SAFETY: plain values.
    let (root, me) = unsafe { (geteuid() == 0, getpid()) };
    let user_ok = root || std::env::var_os("XDG_RUNTIME_DIR").is_some();
    match systemd_run().filter(|_| user_ok) {
        Some(sr) => {
            let unit = format!("admit-{me}-{}", COUNTER.fetch_add(1, Ordering::Relaxed));
            let mut c = Command::new(sr);
            if !root {
                c.arg("--user");
            }
            // systemd's own default, written: the keeper names the scope's folder.
            let slice = if root { "system.slice" } else { "app.slice" };
            c.args(["--scope", "--quiet", "--collect"]).arg(format!("--unit={unit}")).arg(format!("--slice={slice}"));
            c.arg(format!("--property=MemoryMax={}M", req.max_mb.saturating_add(req.file_mb))).arg("--property=MemorySwapMax=0");
            // The rank's kernel weight (DESIGN.md section 10): the human's work gets the cores first. ⚠️ NEVER a
            // CPUQuota: a capped job is slower even on an idle machine.
            c.arg(format!("--property=CPUWeight={}", admit_decide::cores::linux_cpu_weight(req.priority)));
            // Stopping the service this runs in stops the job too (Windows: the job object dies with its holder).
            let mine = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
            if let Some(service) = admit_decide::service_of(&mine, root) {
                static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
                let asked = || Command::new(c.get_program()).arg("--version").output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
                let version = VERSION.get_or_init(|| asked().unwrap_or_default());
                c.args(admit_decide::links_to(service, version));
            }
            c.arg("--").arg(program);
            let owner = keeper::keep(&mut c, Some(&scope_folder(root, slice, &unit)));
            (c, Plan(Some(unit), owner))
        }
        None => {
            let mut c = Command::new(program);
            let owner = keeper::keep(&mut c, None);
            (c, Plan(None, owner))
        }
    }
}

pub fn spawn(mut cmd: Command, plan: Plan, _req: &crate::Request) -> Result<(Child, Kernel, String, bool), String> {
    // 🛑 No keeper, no job: started without one it could outlive its owner.
    let owner = plan.1.map_err(|e| format!("keeper: {e}"))?;
    let child = cmd.spawn().map_err(|e| format!("start: {e}"))?;
    let ceiling = plan.0.is_some();
    Ok((child, Kernel(owner), plan.0.unwrap_or_default(), ceiling))
}

/// The ledger folder watched for a change (an entry or a claim created, removed, renamed). 🛑 MUST be created
/// UNDER the machine lock, after this request's own writes and before the lock is dropped: a change made between
/// the decision and the wait is then still seen (registered first, signalled later), never missed.
/// Linux: an inotify descriptor; macOS: a kqueue that already holds the folder's EVFILT_VNODE (the process
/// events are added to that same queue at wait time, so the folder change queued meanwhile is kept).
pub struct LedgerWatch(c_int, #[allow(dead_code)] c_int);
#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn inotify_init1(flags: c_int) -> c_int;
    fn inotify_add_watch(fd: c_int, path: *const std::ffi::c_char, mask: u32) -> c_int;
}
#[cfg(target_os = "macos")]
#[repr(C)]
struct KEvent {
    ident: usize,
    filter: i16,
    flags: u16,
    fflags: u32,
    data: isize,
    udata: *mut c_void,
}
#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn kqueue() -> c_int;
    fn kevent(kq: c_int, changes: *const KEvent, nchanges: c_int, events: *mut KEvent, nevents: c_int, timeout: *const c_void) -> c_int;
    fn open(path: *const std::ffi::c_char, flags: c_int, ...) -> c_int;
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
unsafe extern "C" {
    fn close(fd: c_int) -> c_int;
}
impl LedgerWatch {
    pub fn new(dir: &Path) -> Option<LedgerWatch> {
        let c = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).ok()?;
        #[cfg(target_os = "linux")]
        {
            const IN_CLOEXEC: c_int = 0o2_000_000;
            // IN_MOVED_FROM | IN_MOVED_TO | IN_CREATE | IN_DELETE: every way an entry or a claim comes or goes.
            const MASK: u32 = 0x40 | 0x80 | 0x100 | 0x200;
            // SAFETY: a descriptor we own (closed in Drop); a NUL-terminated path.
            let fd = unsafe { inotify_init1(IN_CLOEXEC) };
            if fd < 0 {
                return None;
            }
            if unsafe { inotify_add_watch(fd, c.as_ptr(), MASK) } < 0 {
                unsafe { close(fd) };
                return None;
            }
            Some(LedgerWatch(fd, -1))
        }
        #[cfg(target_os = "macos")]
        {
            const O_EVTONLY: c_int = 0x8000;
            const O_CLOEXEC: c_int = 0x0100_0000;
            const EVFILT_VNODE: i16 = -4;
            const EV_ADD: u16 = 1;
            const EV_CLEAR: u16 = 0x20;
            const NOTE_WRITE: u32 = 0x2;
            // SAFETY: two descriptors we own (closed in Drop); the change list is a local of the count given.
            let dfd = unsafe { open(c.as_ptr(), O_EVTONLY | O_CLOEXEC) };
            if dfd < 0 {
                return None;
            }
            let kq = unsafe { kqueue() };
            if kq < 0 {
                unsafe { close(dfd) };
                return None;
            }
            let ch = KEvent { ident: dfd as usize, filter: EVFILT_VNODE, flags: EV_ADD | EV_CLEAR, fflags: NOTE_WRITE, data: 0, udata: std::ptr::null_mut() };
            if unsafe { kevent(kq, &ch, 1, std::ptr::null_mut(), 0, std::ptr::null()) } < 0 {
                unsafe { close(kq) };
                unsafe { close(dfd) };
                return None;
            }
            Some(LedgerWatch(kq, dfd))
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = c;
            None
        }
    }
}
impl Drop for LedgerWatch {
    fn drop(&mut self) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        for fd in [self.0, self.1] {
            if fd >= 0 {
                // SAFETY: descriptors this module opened, closed exactly once.
                unsafe { close(fd) };
            }
        }
    }
}

/// Blocks until one of `pids` exits OR the ledger changes (`watch`): Linux pidfd_open + inotify in one poll,
/// macOS kqueue NOTE_EXIT + EVFILT_VNODE; the kernel wakes us, never a timer. 08/12/2026: with only a claim in
/// the way and no job to wait for, the request was REFUSED at once instead of waiting (relay test red on macOS).
/// Nothing to wait for = Ok (the caller re-decides). `recheck`: memory held OUTSIDE the door, also back after
/// this long (`OUTSIDE_RECHECK`: why).
pub fn wait_any_exit(pids: &[u32], watch: Option<&LedgerWatch>, recheck: Option<std::time::Duration>) -> Result<(), String> {
    if pids.is_empty() && watch.is_none() {
        if let Some(d) = recheck {
            std::thread::sleep(d);
        }
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        #[repr(C)]
        struct PollFd {
            fd: c_int,
            events: i16,
            revents: i16,
        }
        unsafe extern "C" {
            fn syscall(n: i64, ...) -> i64;
            fn poll(fds: *mut PollFd, n: u64, timeout: c_int) -> c_int;
        }
        const PIDFD_OPEN: i64 = 434;
        const ESRCH: i32 = 3;
        // 🛑 A pid already GONE is the very end this waits for (19/12/2026, CI door case 12 hung 120 s, ledger left
        //    with only a yield mark and the waiter's claim): both awaited jobs ended between the decision and the
        //    watch, pidfd_open said ESRCH, the pid was dropped in silence and poll waited for a ledger change that
        //    never came. Gone ⇒ back now, the caller re-decides. NEVER filter a failed open out again.
        let mut gone = false;
        let mut fds: Vec<PollFd> = Vec::with_capacity(pids.len() + 1);
        for p in pids {
            // SAFETY: pidfd_open takes (pid, flags) and returns a descriptor we close below.
            let fd = unsafe { syscall(PIDFD_OPEN, *p as c_int, 0 as c_int) };
            if fd >= 0 {
                fds.push(PollFd { fd: fd as c_int, events: 1, revents: 0 });
            } else if io::Error::last_os_error().raw_os_error() == Some(ESRCH) {
                gone = true;
            }
        }
        if gone {
            for f in &fds {
                unsafe { close(f.fd) };
            }
            return Ok(());
        }
        let owned = fds.len();
        if let Some(w) = watch {
            fds.push(PollFd { fd: w.0, events: 1, revents: 0 });
        }
        if fds.is_empty() {
            return Ok(());
        }
        // SAFETY: a local array of `len` entries.
        let ms = recheck.map_or(-1, |d| d.as_millis().min(c_int::MAX as u128) as c_int);
        let r = unsafe { poll(fds.as_mut_ptr(), fds.len() as u64, ms) };
        let err = io::Error::last_os_error();
        for f in &fds[..owned] {
            unsafe { close(f.fd) };
        }
        if r < 0 { Err(err.to_string()) } else { Ok(()) }
    }
    #[cfg(target_os = "macos")]
    {
        const EVFILT_PROC: i16 = -5;
        const EV_ADD: u16 = 1;
        const NOTE_EXIT: u32 = 0x8000_0000;
        // The watch's queue already holds the folder event; else a queue of our own, closed below.
        // SAFETY: descriptors closed below or by the watch; change and event lists are locals of the counts given.
        let (kq, own) = match watch {
            Some(w) => (w.0, false),
            None => (unsafe { kqueue() }, true),
        };
        if kq < 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        if pids.is_empty() && own {
            unsafe { close(kq) };
            return Ok(());
        }
        let ch: Vec<KEvent> = pids.iter().map(|p| KEvent { ident: *p as usize, filter: EVFILT_PROC, flags: EV_ADD | 0x10, fflags: NOTE_EXIT, data: 0, udata: std::ptr::null_mut() }).collect();
        let mut out = KEvent { ident: 0, filter: 0, flags: 0, fflags: 0, data: 0, udata: std::ptr::null_mut() };
        // struct timespec of macOS (time_t and long: 64 bits on every macOS Rust targets).
        #[repr(C)]
        struct Timespec {
            sec: i64,
            nsec: i64,
        }
        let ts = recheck.map(|d| Timespec { sec: d.as_secs() as i64, nsec: i64::from(d.subsec_nanos()) });
        let tp = ts.as_ref().map_or(std::ptr::null(), |t| t as *const Timespec as *const c_void);
        let r = unsafe { kevent(kq, ch.as_ptr(), ch.len() as c_int, &mut out, 1, tp) };
        let err = io::Error::last_os_error();
        if own {
            unsafe { close(kq) };
        }
        if r < 0 { Err(err.to_string()) } else { Ok(()) }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (pids, watch, recheck);
        Err("waiting for room is not supported on this OS".into())
    }
}

// ---------------------------------------------------------------- Boxes (DESIGN.md sections 3 and 4)

/// RAM, swap and memory available, MB (Linux /proc/meminfo). macOS: `None` (no box there: DESIGN.md 3).
pub fn machine_memory() -> Option<(u64, u64, u64)> {
    #[cfg(target_os = "macos")]
    {
        mac::machine_mb()
    }
    #[cfg(not(target_os = "macos"))]
    {
    let t = fs::read_to_string("/proc/meminfo").ok()?;
    let kb = |k: &str| t.lines().find_map(|l| l.strip_prefix(k)?.trim().trim_end_matches("kB").trim().parse::<u64>().ok());
    Some((kb("MemTotal:")? / 1024, kb("SwapTotal:").unwrap_or(0) / 1024, kb("MemAvailable:")? / 1024))
    }
}

/// A battery is present (Linux power supply class).
pub fn has_battery() -> bool {
    let Ok(rd) = fs::read_dir("/sys/class/power_supply") else { return false };
    rd.flatten().any(|e| fs::read_to_string(e.path().join("type")).is_ok_and(|t| t.trim() == "Battery"))
}

/// Stops a ledger job: its whole systemd scope (the unit the ledger keeps), else its process.
pub fn stop_job(pid: u32, key: Option<&str>) -> bool {
    if let Some(k) = key.filter(|k| !k.is_empty()) {
        let unit = format!("{k}.scope");
        let mut c = Command::new("systemctl");
        // SAFETY: plain value.
        if unsafe { geteuid() } != 0 {
            c.arg("--user");
        }
        if c.args(["kill", "--signal=SIGKILL", &unit]).status().is_ok_and(|s| s.success()) {
            return true;
        }
    }
    // One pid the ledger names (alive: checked by live_entries).
    crate::end_one(pid)
}

/// The desktop's shell is a cgroup on Linux (`session.slice`), never one process.
pub fn shell_pid() -> Option<u32> {
    None
}

/// A desktop session runs (a user's `session.slice` exists).
pub fn has_desktop() -> bool {
    fs::read_dir("/sys/fs/cgroup/user.slice").is_ok_and(|rd| {
        rd.flatten().any(|u| fs::read_dir(u.path()).is_ok_and(|r| r.flatten().any(|m| m.path().join("session.slice").exists())))
    })
}

/// The system's part now, MB: `system.slice` (services) plus memory no cgroup holds (kernel), i.e. everything
/// used that is not under `user.slice`.
pub fn system_now_mb() -> Option<u64> {
    let (total, _, avail) = machine_memory()?;
    let user = admit_decide::cgroup_bytes_to_mb(&fs::read_to_string("/sys/fs/cgroup/user.slice/memory.current").ok()?)?;
    Some(total.saturating_sub(avail).saturating_sub(user))
}

/// What the users' processes hold now (`user.slice`), MB.
pub fn session_now_mb() -> Option<u64> {
    admit_decide::cgroup_bytes_to_mb(&fs::read_to_string("/sys/fs/cgroup/user.slice/memory.current").ok()?)
}

/// The desktop shell's need: the most any user's `session.slice` ever held, MB.
pub fn shell_need_mb() -> Option<u64> {
    let rd = fs::read_dir("/sys/fs/cgroup/user.slice").ok()?;
    let mut best = None;
    for u in rd.flatten() {
        for m in fs::read_dir(u.path()).into_iter().flatten().flatten() {
            if let Some(v) = fs::read_to_string(m.path().join("session.slice/memory.peak")).ok().and_then(|t| admit_decide::cgroup_bytes_to_mb(&t)) {
                best = Some(best.map_or(v, |b: u64| b.max(v)));
            }
        }
    }
    best
}

/// Sets a slice's memory properties through systemd (`systemctl set-property --runtime`: systemd owns the
/// cgroup tree; writing its files behind its back is undone at its next reload).
#[cfg(target_os = "linux")]
pub fn set_slice(slice: &str, props: &[String]) -> io::Result<()> {
    let st = std::process::Command::new("systemctl").args(["set-property", "--runtime", slice]).args(props).status()?;
    if st.success() { Ok(()) } else { Err(io::Error::other(format!("systemctl set-property {slice} {props:?}: {st}"))) }
}

/// The kernel's memory pressure event (PSI trigger on /proc/pressure/memory): woken when tasks stalled on
/// memory for `stall_us` within `window_us`, never polled.
#[cfg(target_os = "linux")]
pub struct Pressure(fs::File);

#[cfg(target_os = "linux")]
impl Pressure {
    pub fn new(stall_us: u64, window_us: u64) -> Option<Pressure> {
        use std::io::Write;
        let mut f = fs::OpenOptions::new().read(true).write(true).open("/proc/pressure/memory").ok()?;
        f.write_all(format!("some {stall_us} {window_us}\0").as_bytes()).ok()?;
        Some(Pressure(f))
    }

    /// Blocks until the trigger fires, or `ms` passed (-1 = no limit). `true` = pressure now.
    pub fn wait(&self, ms: c_int) -> bool {
        use std::os::fd::AsRawFd;
        #[repr(C)]
        struct PollFd {
            fd: c_int,
            events: i16,
            revents: i16,
        }
        unsafe extern "C" {
            fn poll(fds: *mut PollFd, n: u64, timeout: c_int) -> c_int;
        }
        const POLLPRI: i16 = 2;
        let mut p = PollFd { fd: self.0.as_raw_fd(), events: POLLPRI, revents: 0 };
        // SAFETY: one local entry.
        unsafe { poll(&mut p, 1, ms) > 0 && p.revents & POLLPRI != 0 }
    }
}
