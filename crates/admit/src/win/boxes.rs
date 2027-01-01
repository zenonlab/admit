//! The applications' boxes (DESIGN.md section 3): one kernel job per family of programs, one shared total.

use super::*;
use admit_decide::room::{self, FamilyUse, JobIn, Room};
use std::time::{Duration, Instant};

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
/// The door's own jobs (`admit run`, already under a kernel ceiling the door promised) are never boxed again;
/// what they hold is taken off the shared total, which counts the whole session. A door's job started from a boxed
/// program lives in that program's box (Windows nests them): it BRINGS its own ceiling there (`let_go`,
/// `Room::split_with`), never the room of the programs beside it. 🛑 A program in no job NEVER joins a box nested in a foreign job: it would become
/// part of that program's job (and die with it if that job kills on close).
pub struct AppsBox {
    name: String,
    watch: Owned,
    port: Owned,
    room: Mutex<Room>,
    boxes: Mutex<Vec<Family>>,
    /// The door's live jobs, by kernel name, as last read from `source`.
    door: Mutex<(Vec<String>, Vec<Owned>)>,
    /// Who names the door's live jobs (`door_from`).
    source: std::sync::OnceLock<Box<dyn Fn() -> Vec<String>>>,
    /// Plans the shared total afresh when a box runs short (`on_short`).
    short: std::sync::OnceLock<Box<dyn Fn()>>,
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
    /// How often the boxes are looked at whatever the kernel says (`LOOK_EVERY`), and when they are next.
    look: Mutex<(Duration, Instant)>,
}

/// The boxes are looked at this often even when the kernel says nothing. DECLARED time: Microsoft promises no
/// delivery on a job's port, so nobody can tell that a warning was lost. 🛑 NEVER remove it: on 2026-12-23 a sentinel
/// heard nothing for hours and a session was refused memory with 12.9 GB free; the low-memory event, then the only
/// net, never comes while the machine has room.
const LOOK_EVERY: Duration = Duration::from_secs(15);

struct Family {
    job: Owned,
    /// Nested in a job that is not ours: only processes of that job may join it.
    foreign: bool,
    /// Past this, the kernel was to warn, MB (`None`: uncapped, or not split yet).
    warn_mb: Option<u64>,
}

// SAFETY: kernel handles, valid from any thread (see Owned); the list is behind a lock.
unsafe impl Sync for AppsBox {}
unsafe impl Send for AppsBox {}

/// Names missing in a row that end the search for boxes. They are taken lowest first and live as long as the shell, so
/// a hole is the exception.
const NAMES_GAP: usize = 64;
const JOB_ALL_ACCESS: u32 = 0x1F_001F;
const JOB_QUERY_SET: u32 = 0x0006;
const WAIT_TIMED_OUT: i32 = 258;
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_ALREADY_EXISTS: i32 = 183;
const MSG_JOB_MEMORY_LIMIT: u32 = 10;
const MSG_NOTIFICATION_LIMIT: u32 = 11;

unsafe extern "system" {
    fn IsProcessInJob(p: HANDLE, job: HANDLE, result: *mut i32) -> i32;
}

const PROCESS_DUP_HANDLE: u32 = 0x0040;
pub(super) const DUPLICATE_SAME_ACCESS: u32 = 0x2;

unsafe extern "system" {
    pub(super) fn DuplicateHandle(src_process: HANDLE, src: HANDLE, dst_process: HANDLE, dst: *mut HANDLE, access: u32, inherit: i32, options: u32) -> i32;
}

fn in_job(process: HANDLE, job: HANDLE) -> bool {
    let mut r = 0i32;
    // SAFETY: handles valid; the result is a local.
    (unsafe { IsProcessInJob(process, job, &mut r) } != 0) && r != 0
}

/// The processes of a job, nested ones included (JobObjectBasicProcessIdList). None = not readable.
fn job_pids(job: HANDLE) -> Option<Vec<u32>> {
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
    Some(ids.iter().map(|&pid| pid as u32).collect())
}

/// What these processes hold (private commit), MB.
fn held_mb(pids: &[u32]) -> u64 {
    pids.iter().filter_map(|&pid| process_private_mb(pid)).sum()
}

pub(super) fn limits(job: HANDLE) -> Option<ExtendedLimit> {
    let (mut x, mut ret) = (ExtendedLimit::default(), 0u32);
    // SAFETY: a local of the documented size.
    (unsafe { QueryInformationJobObject(job, EXTENDED_LIMIT_CLASS, (&mut x as *mut ExtendedLimit).cast(), std::mem::size_of::<ExtendedLimit>() as u32, &mut ret) } != 0).then_some(x)
}

/// The memory ceiling the kernel holds a job under, MB; 0 = none.
fn ceiling_mb(job: HANDLE) -> u64 {
    limits(job).filter(|x| x.basic.flags & LIMIT_JOB_MEMORY != 0).map_or(0, |x| x.job_memory as u64 / MB)
}

/// The name of the applications' boxes of a session; `ADMIT_APPS_BOX` names others (a test's own).
pub const APPS_BOX: &str = "Local\\admit-apps";

fn box_name(name: &str, foreign: bool, n: usize) -> Vec<u16> {
    wide(OsStr::new(&format!("{name}-{}{n}", if foreign { "f" } else { "s" })))
}

/// Every box of `name` still named. 🛑 NEVER a fixed number of names: the shell keeps each one and the kernel refuses an
/// emptied box to a program of another job, so dead names only pile up (13 of 28 after a day, 2026-12-23); past the
/// 64th, a program ran without any cap. A dead box costs one small kernel object, freed when the desktop ends.
fn named_boxes(name: &str, access: u32) -> impl Iterator<Item = (bool, Owned)> + '_ {
    [false, true].into_iter().flat_map(move |foreign| {
        let mut missing = 0;
        (0..)
            // SAFETY: name NUL-terminated; the handle is owned.
            .map(move |n| Owned::new(unsafe { OpenJobObjectW(access, 0, box_name(name, foreign, n).as_ptr()) }))
            .take_while(move |job| {
                missing = if job.is_some() { 0 } else { missing + 1 };
                missing < NAMES_GAP
            })
            .flatten()
            .map(move |job| (foreign, job))
    })
}

/// Starts a job placed suspended under its ceiling, its ledger entry written. 🛑 The box it was born in (its
/// asker's) gets the ceiling the door just granted FIRST. Attack of 2026-12-23: a 4 GB virtual machine admitted
/// with 12.9 GB free took its asker's box to the cap in one allocation, faster than any warning, and the asker was
/// refused memory. The entry comes before: a sentinel sharing the room again meanwhile reads it (`rebalance`).
pub fn let_go(child: &Child, max_mb: u64) -> io::Result<()> {
    widen(child.as_raw_handle() as HANDLE, max_mb);
    super::resume_threads(child.id());
    Ok(())
}

/// Gives the box `process` lives in `more_mb` of cap: what the door grants a job of its own, at its start or while it runs.
pub(super) fn widen(process: HANDLE, more_mb: u64) {
    let name = std::env::var("ADMIT_APPS_BOX").unwrap_or_else(|_| APPS_BOX.to_string());
    // Query and set only. Refused = another account's box.
    for (_, bx) in named_boxes(&name, JOB_QUERY_SET) {
        if !in_job(process, bx.0) {
            continue;
        }
        if let Some(mut x) = limits(bx.0).filter(|x| x.basic.flags & LIMIT_JOB_MEMORY != 0) {
            x.job_memory = x.job_memory.saturating_add(more_mb.saturating_mul(MB) as usize);
            // SAFETY: a local of the documented size. Refused: the box keeps its cap, the kernel still warns.
            unsafe { SetInformationJobObject(bx.0, EXTENDED_LIMIT_CLASS, (&x as *const ExtendedLimit).cast(), std::mem::size_of::<ExtendedLimit>() as u32) };
        }
    }
}

/// The session a process runs in; None = no such process.
fn session_of(pid: u32) -> Option<u32> {
    let mut s = 0u32;
    // SAFETY: a local.
    (unsafe { ProcessIdToSessionId(pid, &mut s) } != 0).then_some(s)
}

/// Is this program the OS's own? One nobody can read counts as such: never boxed on a guess.
fn os_own(os_dir: Option<&str>, image: Option<&str>) -> bool {
    os_dir.is_none_or(|d| image.is_none_or(|i| under(i, d)))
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
    warning::set(job, None);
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
    // The warning before the cap (Windows 8+). Lost or refused, `look_again` sees the box past it.
    warning::set(job, Some(notify_mb));
    Ok(())
}

impl AppsBox {
    /// Creates (or reopens) the box `name` (a kernel object name: `Local\...` for this session) sharing `room`.
    pub fn open(name: &str, room: Room) -> io::Result<AppsBox> {
        let err = || io::Error::last_os_error();
        // SAFETY: named objects created here and owned.
        let watch = Owned::new(unsafe { CreateJobObjectW(std::ptr::null_mut(), wide(OsStr::new(&format!("{name}-watch"))).as_ptr()) }).ok_or_else(err)?;
        // ERROR_ALREADY_EXISTS: reopened, its name is already kept alive.
        let watch_new = io::Error::last_os_error().raw_os_error() != Some(ERROR_ALREADY_EXISTS);
        let port = Owned::new(unsafe { CreateIoCompletionPort(INVALID, std::ptr::null_mut(), 0, 1) }).ok_or_else(err)?;
        let b = AppsBox { name: name.to_string(), watch, port, room: Mutex::new(room), boxes: Mutex::new(Vec::new()), door: Mutex::new((Vec::new(), Vec::new())), source: std::sync::OnceLock::new(), short: std::sync::OnceLock::new(), never: Mutex::new(vec![std::process::id()]), keeper: Mutex::new(None), watch_new, look: Mutex::new((LOOK_EVERY, Instant::now() + LOOK_EVERY)) };
        let mut deaf = usize::from(!b.listen(b.watch.0, 0));
        {
            let mut boxes = b.boxes.lock().unwrap_or_else(|e| e.into_inner());
            for (foreign, job) in named_boxes(name, JOB_ALL_ACCESS) {
                deaf += usize::from(!b.listen(job.0, boxes.len() + 1));
                boxes.push(Family { job, foreign, warn_mb: None });
            }
        }
        if deaf > 0 {
            crate::err(format_args!("admit: {name}: {deaf} box(es) refuse to report births and warnings: seen by the look every {} s only", LOOK_EVERY.as_secs()));
        }
        b.set_room(room)?;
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

    /// Has the kernel report `job` on our port. 🛑 The port it has is taken off FIRST (Microsoft, Windows 8+: a null
    /// port removes the association). Attack of 2026-12-23: a job keeps the port of the sentinel that boxed it and
    /// REFUSES another; every replacement of the sentinel left it deaf, the caps frozen, a session refused memory
    /// with 12.9 GB free.
    fn listen(&self, job: HANDLE, key: usize) -> bool {
        let set = |key: usize, port: HANDLE| {
            let info = CompletionPortInfo { key: key as *mut c_void, port };
            // SAFETY: a local of the documented size.
            unsafe { SetInformationJobObject(job, ASSOCIATE_COMPLETION_PORT_CLASS, (&info as *const CompletionPortInfo).cast(), std::mem::size_of::<CompletionPortInfo>() as u32) != 0 }
        };
        set(0, std::ptr::null_mut());
        set(key, self.port.0)
    }

    /// Changes the shared total live (the planner lends or takes back). Never under what a box holds: nothing is
    /// killed by this call.
    pub fn set_room(&self, room: Room) -> io::Result<()> {
        *self.room.lock().unwrap_or_else(|e| e.into_inner()) = room;
        self.rebalance()
    }

    /// `source` names the door's live jobs (`door_jobs`): never boxed again, what they hold is not the families' room.
    /// 🛑 Asked at every split, never a list kept from an earlier event: a job started since would be narrowed.
    pub fn door_from<F>(&self, source: F) where F: Fn() -> Vec<String>, F: Send, F: Sync, F: 'static {
        let _ = self.source.set(Box::new(source));
    }

    /// Reads the door's jobs again; `true` = they changed.
    fn read_door(&self) -> bool {
        let names = self.source.get().map_or_else(Vec::new, |s| s());
        let mut door = self.door.lock().unwrap_or_else(|e| e.into_inner());
        if door.0 == names {
            return false;
        }
        // SAFETY: name NUL-terminated; the handle is owned (query access only).
        door.1 = names.iter().filter_map(|k| Owned::new(unsafe { OpenJobObjectW(0x0004, 0, wide(OsStr::new(k)).as_ptr()) })).collect();
        door.0 = names;
        true
    }

    /// `plan` (measure, `set_room`) runs when a box nears its cap. 🛑 Without it a build long over keeps its room.
    pub fn on_short<F>(&self, plan: F) where F: Fn(), F: Send, F: Sync, F: 'static {
        let _ = self.short.set(Box::new(plan));
    }

    /// Splits the total between the families by what each holds (`Room::split_with`: the last gate). Done again when a
    /// door's job was written meanwhile: `let_go` had widened its box, this split would have taken that back.
    pub fn rebalance(&self) -> io::Result<()> {
        self.read_door();
        let mut done = self.split_once();
        for _ in 0..8 {
            if !self.read_door() {
                break;
            }
            done = self.split_once();
        }
        done
    }

    /// One split; a family whose programs all exited is dropped.
    fn split_once(&self) -> io::Result<()> {
        let mut boxes = self.boxes.lock().unwrap_or_else(|e| e.into_inner());
        let read: Vec<Option<Vec<u32>>> = boxes.iter().map(|f| job_pids(f.job.0)).collect();
        let mut keep = read.iter().map(|r| r.as_ref().is_none_or(|p| !p.is_empty()));
        boxes.retain(|_| keep.next().unwrap_or(true));
        let jobs: Vec<JobIn> = {
            let door = self.door.lock().unwrap_or_else(|e| e.into_inner());
            door.1.iter().filter_map(|j| job_pids(j.0).map(|pids| JobIn { held_mb: held_mb(&pids), ceiling_mb: ceiling_mb(j.0), pids })).collect()
        };
        let families: Vec<FamilyUse> = read.into_iter().filter(|r| r.as_ref().is_none_or(|p| !p.is_empty())).map(Option::unwrap_or_default).map(|pids| FamilyUse { held_mb: held_mb(&pids), pids }).collect();
        let caps = self.room.lock().unwrap_or_else(|e| e.into_inner()).split_with(&jobs, &families, memory_left_mb());
        let never = self.never.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut first_err = None;
        for (f, (cap, notify)) in boxes.iter_mut().zip(caps) {
            let free = job_holds_any(f.job.0, &never);
            f.warn_mb = (!free).then_some(notify);
            let r = if free { clear_job_cap(f.job.0) } else { set_job_cap(f.job.0, cap, notify) };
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
            let x = limits(f.job.0)?;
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
            self.read_door();
            if self.door.lock().unwrap_or_else(|e| e.into_inner()).1.iter().any(|j| in_job(h.0, j.0)) {
                return Err(io::Error::other("held by the door under its own ceiling"));
            }
            let foreign = in_job(h.0, std::ptr::null_mut()) && !in_job(h.0, self.watch.0);
            // SAFETY: handles owned; the kernel refuses a box outside the process's hierarchy, nothing else changes.
            // Never into a family that holds the shell: it is uncapped.
            if boxes.iter().filter(|f| f.foreign == foreign && !job_holds_any(f.job.0, &never_now)).any(|f| unsafe { AssignProcessToJobObject(f.job.0, h.0) } != 0) {
                return Ok(());
            }
            // SAFETY: a named job created here and owned; a name already taken is another box's.
            let job = (0..).find_map(|n| match Owned::new(unsafe { CreateJobObjectW(std::ptr::null_mut(), box_name(&self.name, foreign, n).as_ptr()) }) {
                Some(_) if io::Error::last_os_error().raw_os_error() == Some(ERROR_ALREADY_EXISTS) => None,
                Some(job) => Some(Ok(job)),
                None if io::Error::last_os_error().raw_os_error() == Some(ERROR_ACCESS_DENIED) => None,
                None => Some(Err(io::Error::last_os_error())),
            });
            let job = job.unwrap_or_else(|| Err(io::Error::other("no free box name")))?;
            self.keep_alive(job.0);
            // SAFETY: an EMPTY job, capped by the split right after: the kernel nests it in the process's own job.
            if unsafe { AssignProcessToJobObject(job.0, h.0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            self.listen(job.0, boxes.len() + 1);
            boxes.push(Family { job, foreign, warn_mb: None });
            true
        };
        if created {
            self.rebalance()?;
        }
        Ok(())
    }

    /// The next process born in a watched tree; `None` after `ms` milliseconds without one (`u32::MAX` = as long as
    /// the port lives). A box near or at its cap on the way: the free room is split again before going on. The kernel
    /// wakes this; the boxes are looked at every `LOOK_EVERY` besides.
    pub fn next_born(&self, ms: u32) -> Option<u32> {
        let end = (ms != u32::MAX).then(|| Instant::now() + Duration::from_millis(ms.into()));
        loop {
            let look = self.look.lock().unwrap_or_else(|e| e.into_inner()).1;
            let wait = end.map_or(look, |e| e.min(look)).saturating_duration_since(Instant::now());
            let (mut msg, mut key, mut ov) = (0u32, 0usize, std::ptr::null_mut());
            // SAFETY: the port is owned; the three outputs are locals.
            let said = unsafe { GetQueuedCompletionStatus(self.port.0, &mut msg, &mut key, &mut ov, wait.as_millis() as u32 + 1) } != 0;
            if !said && io::Error::last_os_error().raw_os_error() != Some(WAIT_TIMED_OUT) {
                return None;
            }
            let now = Instant::now();
            if now >= look {
                self.look_again();
                let mut l = self.look.lock().unwrap_or_else(|e| e.into_inner());
                l.1 = Instant::now() + l.0;
            }
            match msg {
                _ if !said => {
                    if end.is_some_and(|e| now >= e) {
                        return None;
                    }
                }
                MSG_NEW_PROCESS => return Some(ov as usize as u32),
                MSG_NOTIFICATION_LIMIT | MSG_JOB_MEMORY_LIMIT if key >= 1 => self.ran_short(),
                _ => {}
            }
        }
    }

    /// A box nears its cap: split at once with the plan at hand (measuring again can take seconds), then with a fresh one.
    fn ran_short(&self) {
        let _ = self.rebalance();
        if let Some(plan) = self.short.get() {
            plan();
        }
    }

    /// Looks every `every` from now on (a test's own pace; the sentinel keeps `LOOK_EVERY`).
    pub fn look_every(&self, every: Duration) {
        *self.look.lock().unwrap_or_else(|e| e.into_inner()) = (every, Instant::now() + every);
    }

    /// What the kernel should have said, read from the boxes themselves: a program of the watched tree in no box is
    /// boxed, a box past its warning is planned again. One query per box and per program held.
    fn look_again(&self) {
        self.read_door();
        let never = self.never.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut held: Vec<u32> = self.door.lock().unwrap_or_else(|e| e.into_inner()).1.iter().filter_map(|j| job_pids(j.0)).flatten().collect();
        let mut short = false;
        for f in self.boxes.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            let pids = job_pids(f.job.0).unwrap_or_default();
            if pids.iter().any(|p| never.contains(p)) {
                continue;
            }
            short |= room::past_warning(held_mb(&pids), f.warn_mb);
            held.extend(pids);
        }
        let held: std::collections::HashSet<u32> = held.into_iter().chain(never).collect();
        for pid in job_pids(self.watch.0).unwrap_or_default().into_iter().filter(|p| !held.contains(p)) {
            let _ = self.adopt(pid);
        }
        if short {
            self.ran_short();
        }
    }

    /// Boxes what the user runs (`plan::boxed`: the shell's tree, and every program of the user that is not the
    /// OS's own), except `keep`. Other accounts' and other sessions' processes are never touched. Returns how
    /// many were boxed by this call or already.
    pub fn adopt_tree(&self, root: u32, keep: &[u32]) -> usize {
        let mut procs = Vec::new();
        each_process_parent(|pid, parent| procs.push((pid, parent, start_time(pid).unwrap_or(u64::MAX))));
        let os_dir = windows_dir();
        let tree = admit_decide::plan::boxed(&procs, root, |pid| os_own(os_dir.as_deref(), image_of(pid).as_deref()));
        let Some(mine) = my_token_user() else { return 0 };
        let Some(session) = session_of(std::process::id()) else { return 0 };
        // Same user AND same session: another session of this user has its own sentinel and its own box.
        let here = |pid: u32| session_of(pid) == Some(session);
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
        let Some(session) = session_of(std::process::id()) else { return 0 };
        let mut n = 0;
        each_process(|pid, _| {
            if keep.contains(&pid) || session_of(pid) != Some(session) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_nobody_can_read_is_the_systems_own() {
        assert!(os_own(None, Some("/apps/a.exe")) && os_own(Some("/system/"), None));
        assert!(os_own(Some("/system/"), Some("/system/a.exe")) && !os_own(Some("/system/"), Some("/apps/a.exe")));
    }

    #[test]
    fn a_session_is_read_or_said_unknown() {
        assert!(session_of(std::process::id()).is_some());
        assert_eq!(session_of(u32::MAX), None, "no such process: in no session, never boxed");
    }

    /// A shell that ended must not leave every box counted as holding it: a box holding the shell has no cap.
    #[test]
    fn a_dead_pid_is_in_no_job_and_a_refused_port_is_said() {
        let bx = AppsBox::open(&format!("Local\\admit-unit-test-{}", std::process::id()), Room::plan(96, 0, 0, None, 0)).unwrap();
        assert!(!job_holds_any(bx.watch.0, &[0]), "pid 0 is never openable");
        assert!(bx.listen(bx.watch.0, 0), "a job of ours reports on our port");
        assert!(!bx.listen(std::ptr::null_mut(), 0), "no job, no port: deaf, and said");
    }
}
