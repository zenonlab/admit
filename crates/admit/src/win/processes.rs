//! The machine's processes, read from one toolhelp snapshot each time: who runs, who started it, from which file.

use super::{CreateToolhelp32Snapshot, HANDLE, OpenProcess, Owned, Process32FirstW, Process32NextW, ProcessEntry32W, QUERY_LIMITED};
use std::path::PathBuf;

unsafe extern "system" {
    fn QueryFullProcessImageNameW(p: HANDLE, flags: u32, buf: *mut u16, size: *mut u32) -> i32;
}

/// Every process whose program is `name` (with or without `.exe`), and the file it runs, renamed since or not
/// (`None`: this account may not ask).
pub fn programs_named(name: &str) -> Vec<(u32, Option<PathBuf>)> {
    let mut out = Vec::new();
    each_process(|pid, exe| {
        if exe.to_ascii_lowercase().trim_end_matches(".exe") == name {
            out.push((pid, image_of(pid).map(PathBuf::from)));
        }
    });
    out
}

pub(super) fn each_process(mut f: impl FnMut(u32, &str)) {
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

pub(super) fn each_process_parent(mut f: impl FnMut(u32, u32)) {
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

/// The full path of a process's program (QueryFullProcessImageNameW), lower case; None = not readable.
pub(super) fn image_of(pid: u32) -> Option<String> {
    let h = Owned::new(unsafe { OpenProcess(QUERY_LIMITED, 0, pid) })?;
    let mut b = [0u16; 1024];
    let mut n = b.len() as u32;
    // SAFETY: handle owned; buffer and length are locals.
    (unsafe { QueryFullProcessImageNameW(h.0, 0, b.as_mut_ptr(), &mut n) } != 0).then(|| String::from_utf16_lossy(&b[..n as usize]).to_lowercase())
}
