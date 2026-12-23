//! The boxes on the real OS (DESIGN.md sections 3, 4 and 8): a capped box holds a whole tree of processes, the
//! shell stays outside it, a program born in the watched tree is boxed by the kernel's report. The processes are
//! THIS test binary run as `role` with a role in ADMIT_BOX_ROLE. 🛑 Never `adopt_session` here: it would box the
//! session running the tests.

use std::process::Command;

const ROLE: &str = "ADMIT_BOX_ROLE";

fn me() -> std::path::PathBuf {
    std::env::current_exe().unwrap()
}

/// A small box of a test: that much and no guarantee past it.
#[cfg(windows)]
fn exactly(mb: u64) -> admit::decide::room::Room {
    admit::decide::room::Room::plan(mb, 0, 0, None, 0)
}

fn role_cmd(role: &str) -> Command {
    let mut c = Command::new(me());
    c.args(["--exact", "role", "--quiet", "--nocapture"]).env(ROLE, role);
    c
}

/// `eat:<MB>` commits and touches that much, exits 0 (or dies when the cap refuses it);
/// `shell:<wait ms>:<MB>` waits, starts an eater of MB, exits 0 if the eater FAILED (it was boxed) and 3 if it
/// passed: the shell itself survives the full box.
#[test]
fn role() {
    match std::env::var(ROLE).as_deref() {
        Ok(r) if r.starts_with("eat:") => {
            let v = vec![1u8; r[4..].parse::<usize>().unwrap() << 20];
            std::process::exit(i32::from(v[v.len() / 2] != 1));
        }
        // Writes MB into a RAM file system (tmpfs), keeps it, exits 0: charged to the writer's cgroup.
        Ok(r) if r.starts_with("shm:") => {
            let mb: usize = r[4..].parse().unwrap();
            let path = format!("/dev/shm/admit-box-test-{}", std::process::id());
            let ok = std::fs::write(&path, vec![1u8; mb << 20]).is_ok();
            let _ = std::fs::remove_file(&path);
            std::process::exit(i32::from(!ok));
        }
        // Starts N eaters of MB at once (a fork bomb in small): exits 0 only if ALL of them passed.
        Ok(r) if r.starts_with("many:") => {
            let mut p = r[5..].split(':');
            let n: usize = p.next().unwrap().parse().unwrap();
            let mb = p.next().unwrap().to_string();
            let kids: Vec<_> = (0..n).map(|_| role_cmd(&format!("hold:{mb}")).spawn().unwrap()).collect();
            let all = kids.into_iter().all(|mut k| k.wait().is_ok_and(|s| s.success()));
            std::process::exit(i32::from(!all));
        }
        // Eats MB and holds it a moment, so siblings overlap.
        Ok(r) if r.starts_with("hold:") => {
            let v = vec![1u8; r[5..].parse::<usize>().unwrap() << 20];
            std::thread::sleep(std::time::Duration::from_millis(500));
            std::process::exit(i32::from(v[v.len() / 2] != 1));
        }
        // Waits, then eats MB: exits 0 only if the memory was given (time for the test to box it first).
        Ok(r) if r.starts_with("late:") => {
            let mut p = r[5..].split(':');
            std::thread::sleep(std::time::Duration::from_millis(p.next().unwrap().parse().unwrap()));
            let v = vec![1u8; p.next().unwrap().parse::<usize>().unwrap() << 20];
            std::process::exit(i32::from(v[v.len() / 2] != 1));
        }
        // A runaway: waits DELAY ms, grows by CHUNK MB (touched) until refused or MAX MB, prints what it got; a 4th
        // number = a rest between two chunks, ms.
        Ok(r) if r.starts_with("grow:") => {
            let mut p = r[5..].split(':');
            std::thread::sleep(std::time::Duration::from_millis(p.next().unwrap().parse().unwrap()));
            let chunk: usize = p.next().unwrap().parse().unwrap();
            let max: usize = p.next().unwrap().parse().unwrap();
            let rest = std::time::Duration::from_millis(p.next().map_or(0, |r| r.parse().unwrap()));
            let mut held: Vec<Vec<u8>> = Vec::new();
            while held.len() * chunk < max {
                let mut v: Vec<u8> = Vec::new();
                if v.try_reserve_exact(chunk << 20).is_err() {
                    break;
                }
                // SAFETY: the capacity was just reserved; bytes written before the length covers them (a memset: fast even unoptimized).
                unsafe {
                    std::ptr::write_bytes(v.as_mut_ptr(), 1, chunk << 20);
                    v.set_len(chunk << 20);
                }
                held.push(v);
                std::thread::sleep(rest);
            }
            println!("grew {} MB", held.len() * chunk);
            if std::env::var_os("ADMIT_BOX_KEEP").is_some() {
                let _ = std::io::Read::read(&mut std::io::stdin(), &mut [0u8; 1]);
            }
            std::process::exit(0);
        }
        // Waits, starts a program that lives a while, prints its pid, ends with it.
        Ok(r) if r.starts_with("kid:") => {
            std::thread::sleep(std::time::Duration::from_millis(r[4..].parse().unwrap()));
            // Its own output: the reader of ours stops at the pid, and a closed pipe would end the kid at once.
            let mut kid = role_cmd("late:20000:1").stdout(std::process::Stdio::null()).spawn().unwrap();
            println!("kid {}", kid.id());
            std::process::exit(i32::from(kid.wait().is_err()));
        }
        Ok(r) if r.starts_with("shell:") => {
            let mut p = r[6..].split(':');
            let wait: u64 = p.next().unwrap().parse().unwrap();
            let mb = p.next().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(wait));
            let st = role_cmd(&format!("eat:{mb}")).status().unwrap();
            // The shell allocates AFTER its box-mate failed: it still can (it is outside the box).
            let mine = vec![1u8; 64 << 20];
            std::process::exit(if st.success() { 3 } else if mine[1] == 1 { 0 } else { 4 });
        }
        // In a box: `door:<ceiling MB>:<child MB>:<own MB>` waits to be boxed, starts a job by the door that takes its
        // MB at once and holds it, then takes its own MB beside it: exits 0 if both got their memory.
        Ok(r) if r.starts_with("door:") => {
            let n: Vec<u64> = r[5..].split(':').map(|v| v.parse().unwrap()).collect();
            std::thread::sleep(std::time::Duration::from_millis(1_000));
            let req = admit::Request { name: "box test", max_mb: n[0], ..Default::default() };
            let mut job = admit::run(&req, me(), |c| {
                c.args(["--exact", "role", "--quiet", "--nocapture"]).env(ROLE, format!("hold:{}", n[1]));
            })
            .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(400));
            let mut mine: Vec<u8> = Vec::new();
            let got = mine.try_reserve_exact((n[2] as usize) << 20).is_ok();
            let child = job.wait().unwrap().success();
            println!("job {child} asker {got}");
            std::process::exit(i32::from(!(child && got)));
        }
        // As `door:`, the job raised while it runs: its ceiling is near what it holds, the box takes what it gains.
        #[cfg(windows)]
        Ok(r) if r.starts_with("raise:") => {
            let n: Vec<u64> = r[6..].split(':').map(|v| v.parse().unwrap()).collect();
            std::thread::sleep(std::time::Duration::from_millis(1_000));
            let req = admit::Request { name: "box test", max_mb: n[0], ..Default::default() };
            let mut job = admit::run(&req, me(), |c| {
                c.args(["--exact", "role", "--quiet", "--nocapture"]).env(ROLE, format!("grow:0:{}:{}", n[1], n[1]));
                c.env("ADMIT_BOX_KEEP", "1").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null());
            })
            .unwrap();
            // Until it holds its memory: the kernel's own peak says so.
            while job.hold().peak_mb().is_none_or(|p| p < n[1]) {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let raised = job.hold().grow(None);
            let mut mine: Vec<u8> = Vec::new();
            let got = mine.try_reserve_exact((n[2] as usize) << 20).is_ok();
            drop(job.child().stdin.take());
            let _ = job.wait();
            println!("raised {raised:?} asker {got}");
            std::process::exit(0);
        }
        _ => {}
    }
}

/// Attack of DESIGN.md section 3 (a full applications box froze the shell living in it) and section 4 (a program
/// born in the shell's tree is boxed when the kernel reports it).
#[cfg(windows)]
#[test]
fn a_full_box_stops_its_program_never_the_shell() {
    let name = format!("Local\\admit-box-test-{}", std::process::id());
    let bx = std::sync::Arc::new(admit::AppsBox::open(&name, exactly(96)).unwrap());
    // The shell waits long enough for the kernel's report to box its child before it eats.
    let mut shell = role_cmd("shell:400:300").spawn().unwrap();
    bx.watch(shell.id()).unwrap();
    let born = std::sync::Arc::clone(&bx);
    let t = std::thread::spawn(move || {
        let mut n = 0;
        while let Some(pid) = born.next_born(5_000) {
            if born.adopt(pid).is_ok() {
                n += 1;
            }
        }
        n
    });
    // The kernel reports the shell itself on the port when it is watched: it must never be boxed.
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(!bx.holds(shell.id()), "the shell was boxed (the kernel reports it as born when watched)");
    let st = shell.wait().unwrap();
    assert_eq!(st.code(), Some(0), "0 = the eater was stopped by the box and the shell lived on; 3 = the eater was never boxed");
    assert!(t.join().unwrap() >= 1, "the kernel reported the eater's birth");
    assert!(bx.peak_mb().unwrap() >= 96, "the box reached its cap: {:?}", bx.peak_mb());
    // The cap moves live.
    bx.set_room(exactly(512)).unwrap();
}

/// Attack measured on a real desktop: a kernel object's name dies with its last handle, so a restarted sentinel
/// lost its boxes (they lived on with stale caps). The shell keeps a copy of each handle: a second sentinel
/// (the first one gone) reopens the same boxes by name.
#[cfg(windows)]
#[test]
fn a_restarted_sentinel_finds_its_boxes_again() {
    let name = format!("Local\\admit-restart-test-{}", std::process::id());
    let mut shell = role_cmd("late:3000:1").spawn().unwrap();
    let mut app = role_cmd("late:3000:1").spawn().unwrap();
    {
        let first = admit::AppsBox::open(&name, exactly(256)).unwrap();
        first.watch(shell.id()).unwrap();
        first.adopt(app.id()).unwrap();
        assert!(first.holds(app.id()));
    }
    let second = admit::AppsBox::open(&name, exactly(256)).unwrap();
    assert!(second.holds(app.id()), "the box was lost with the first sentinel's handles");
    let _ = app.kill();
    let _ = shell.kill();
    let _ = (app.wait(), shell.wait());
}

/// Attack measured on a real desktop (DESIGN.md section 3): the terminal, the AI client and the browser were each
/// already in a job of their own, and Windows refuses them a box that already holds other programs. A program in
/// a foreign job is boxed in a box nested in ITS job, under the same shared total.
#[cfg(windows)]
#[test]
fn a_program_already_in_a_job_of_its_own_is_boxed_in_its_family() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attr: *mut std::ffi::c_void, name: *const u16) -> *mut std::ffi::c_void;
        fn AssignProcessToJobObject(job: *mut std::ffi::c_void, p: *mut std::ffi::c_void) -> i32;
        fn CloseHandle(h: *mut std::ffi::c_void) -> i32;
    }
    use std::os::windows::io::AsRawHandle;
    let name = format!("Local\\admit-family-test-{}", std::process::id());
    let bx = admit::AppsBox::open(&name, exactly(96)).unwrap();
    // Small first: it fits; then the same family asks more than the total.
    for (mb, fits) in [(16, true), (300, false)] {
        let mut child = role_cmd(&format!("late:600:{mb}")).spawn().unwrap();
        // SAFETY: an unnamed job of this test; the child's handle lives as long as `child`.
        let foreign = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
        assert!(!foreign.is_null());
        assert_ne!(unsafe { AssignProcessToJobObject(foreign, child.as_raw_handle().cast()) }, 0, "the program's own job");
        bx.adopt(child.id()).expect("boxed in a box nested in its own job");
        assert_eq!(child.wait().unwrap().success(), fits, "{mb} MB under a shared total of 96");
        unsafe { CloseHandle(foreign) };
    }
    assert!(bx.peak_mb().unwrap() >= 16);
}

/// A runaway growing in small steps (the real case: a leak, a tab, a build) is stopped at the shared total, not
/// before: the kernel warns halfway, the room is split again, until none is left (`plan::split_caps`).
#[cfg(windows)]
#[test]
fn a_runaway_family_grows_to_the_shared_total_and_no_further() {
    let name = format!("Local\\admit-runaway-test-{}", std::process::id());
    let bx = std::sync::Arc::new(admit::AppsBox::open(&name, exactly(512)).unwrap());
    let events = std::sync::Arc::clone(&bx);
    // The port's warnings are served while the runaway grows (the sentinel's thread does this).
    std::thread::spawn(move || while events.next_born(3_000).is_some() {});
    let child = role_cmd("grow:500:16:4000").stdout(std::process::Stdio::piped()).spawn().unwrap();
    bx.adopt(child.id()).expect("boxed");
    let out = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    let grew: u64 = said.lines().find(|l| l.starts_with("grew ")).unwrap_or_default().trim_start_matches("grew ").trim_end_matches(" MB").parse().expect(&said);
    assert!((256..=512).contains(&grew), "grew {grew} MB under a total of 512: halfway warnings must hand it the rest, never more");
}

/// Programs of ONE job share ONE box: a box each would leave a dead name behind for every program.
#[cfg(windows)]
#[test]
fn programs_of_one_job_share_one_box() {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attr: *mut c_void, name: *const u16) -> *mut c_void;
        fn OpenJobObjectW(access: u32, inherit: i32, name: *const u16) -> *mut c_void;
        fn AssignProcessToJobObject(job: *mut c_void, p: *mut c_void) -> i32;
    }
    use std::os::windows::io::AsRawHandle;
    let name = format!("Local\\admit-share-test-{}", std::process::id());
    let bx = admit::AppsBox::open(&name, exactly(256)).unwrap();
    // SAFETY: an unnamed job of this test, closed with the process.
    let own = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
    let mut kids: Vec<_> = (0..2).map(|_| role_cmd("late:3000:1").spawn().unwrap()).collect();
    for k in &kids {
        // SAFETY: both handles live as long as this loop.
        assert_ne!(unsafe { AssignProcessToJobObject(own, k.as_raw_handle().cast()) }, 0);
        bx.adopt(k.id()).unwrap();
        assert!(bx.holds(k.id()));
    }
    let there = |n: u32| {
        let w: Vec<u16> = format!("{name}-f{n}\0").encode_utf16().collect();
        // SAFETY: a NUL-terminated name, query access.
        !unsafe { OpenJobObjectW(0x0004, 0, w.as_ptr()) }.is_null()
    };
    assert!(there(0) && !there(1), "one box for the job, not one per program");
    for k in &mut kids {
        let _ = k.kill();
        let _ = k.wait();
    }
}

/// Attack of 2026-12-23: the shell keeps every box's name, so each family gone left a dead one behind; past the 64th a
/// program ran without any cap. There is no last name, and a sentinel started since finds every box again.
#[cfg(windows)]
#[test]
fn no_number_of_dead_boxes_leaves_a_program_out() {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attr: *mut c_void, name: *const u16) -> *mut c_void;
    }
    let name = format!("Local\\admit-names-test-{}", std::process::id());
    // Dead boxes, their names held by this process as the shell holds them.
    for (kind, n) in (0..200).flat_map(|n| [("s", n), ("f", n)]) {
        let w: Vec<u16> = format!("{name}-{kind}{n}\0").encode_utf16().collect();
        // SAFETY: a NUL-terminated name; the job lives as long as this process.
        assert!(!unsafe { CreateJobObjectW(std::ptr::null_mut(), w.as_ptr()) }.is_null());
    }
    let bx = admit::AppsBox::open(&name, exactly(256)).unwrap();
    let mut kids: Vec<_> = (0..2).map(|_| role_cmd("late:20000:1").spawn().unwrap()).collect();
    let boxed: Vec<_> = kids.iter().map(|k| bx.adopt(k.id()).map(|()| bx.holds(k.id()))).collect();
    let next = admit::AppsBox::open(&name, exactly(256)).unwrap();
    let found = kids.iter().all(|k| next.holds(k.id()));
    for k in &mut kids {
        let _ = k.kill();
        let _ = k.wait();
    }
    assert!(boxed.iter().all(|b| matches!(b, Ok(true))), "a program was left without a box: {boxed:?}");
    assert!(found, "the next sentinel does not see a box past the dead ones");
}

/// Attack of 2026-12-23: a plan worth nothing (here made before the program held anything: 512 MB for one that needs 800) capped every
/// program at what it held. The last gate counts again what is held and left: the program goes on.
#[cfg(windows)]
#[test]
fn a_plan_worth_nothing_never_stops_a_program() {
    let name = format!("Local\\admit-zero-test-{}", std::process::id());
    let bx = std::sync::Arc::new(admit::AppsBox::open(&name, admit::decide::room::Room::plan(0, 0, 0, None, 512)).unwrap());
    let events = std::sync::Arc::clone(&bx);
    std::thread::spawn(move || while events.next_born(3_000).is_some() {});
    let child = role_cmd("grow:500:4:800").stdout(std::process::Stdio::piped()).spawn().unwrap();
    bx.adopt(child.id()).expect("boxed");
    let out = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(said.contains("grew 800 MB"), "stopped by an old plan with memory left: {said}");
}

/// Attack of 2026-12-23: the boxes kept a plan made while a build held its promise, long after the build ended, and
/// every program was refused memory the machine had. A box near its cap has the room planned again first.
#[cfg(windows)]
#[test]
fn a_box_running_short_is_planned_again_before_it_refuses() {
    let name = format!("Local\\admit-short-test-{}", std::process::id());
    let bx = std::sync::Arc::new(admit::AppsBox::open(&name, exactly(96)).unwrap());
    let again = std::sync::Arc::downgrade(&bx);
    bx.on_short(move || {
        if let Some(b) = again.upgrade() {
            b.set_room(exactly(1024)).unwrap();
        }
    });
    let events = std::sync::Arc::clone(&bx);
    std::thread::spawn(move || while events.next_born(3_000).is_some() {});
    let child = role_cmd("grow:500:4:300").stdout(std::process::Stdio::piped()).spawn().unwrap();
    bx.adopt(child.id()).expect("boxed");
    let out = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(said.contains("grew 300 MB"), "refused under a stale plan of 96 MB: {said}");
}

/// Attack of 2026-12-23 (12.9 GB free, a session refused memory): the kernel kept sending the boxes' warnings to the
/// port of the sentinel that had been replaced, so the new one was deaf: no birth, no warning, caps frozen for good.
#[cfg(windows)]
#[test]
fn a_replaced_sentinel_still_hears_its_boxes() {
    let name = format!("Local\\admit-heir-test-{}", std::process::id());
    let mut shell = role_cmd("late:20000:1").spawn().unwrap();
    let child = role_cmd("grow:1000:4:300").stdout(std::process::Stdio::piped()).spawn().unwrap();
    {
        let first = admit::AppsBox::open(&name, exactly(96)).unwrap();
        first.watch(shell.id()).unwrap();
        first.adopt(child.id()).unwrap();
    }
    let bx = std::sync::Arc::new(admit::AppsBox::open(&name, exactly(96)).unwrap());
    let again = std::sync::Arc::downgrade(&bx);
    bx.on_short(move || {
        if let Some(b) = again.upgrade() {
            b.set_room(exactly(1024)).unwrap();
        }
    });
    let events = std::sync::Arc::clone(&bx);
    std::thread::spawn(move || while events.next_born(3_000).is_some() {});
    let out = child.wait_with_output().unwrap();
    let _ = (shell.kill(), shell.wait());
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(said.contains("grew 300 MB"), "the warnings still go to the sentinel that is gone: {said}");
}

/// The class behind it, whatever takes the kernel's voice away (here another program holding the port, which says nothing):
/// the sentinel looks at its boxes itself. A program past its warning gets room, a program just born is boxed.
#[cfg(windows)]
#[test]
fn a_sentinel_that_hears_nothing_still_looks_at_its_boxes() {
    use std::io::BufRead;
    let name = format!("Local\\admit-deaf-test-{}", std::process::id());
    let mut shell = role_cmd("kid:800").stdout(std::process::Stdio::piped()).spawn().unwrap();
    let child = role_cmd("grow:800:8:240:60").stdout(std::process::Stdio::piped()).spawn().unwrap();
    let bx = std::sync::Arc::new(admit::AppsBox::open(&name, exactly(96)).unwrap());
    bx.watch(shell.id()).unwrap();
    bx.adopt(child.id()).unwrap();
    let _thief = admit::AppsBox::open(&name, exactly(96)).unwrap();
    let again = std::sync::Arc::downgrade(&bx);
    bx.on_short(move || {
        if let Some(b) = again.upgrade() {
            b.set_room(exactly(1024)).unwrap();
        }
    });
    bx.look_every(std::time::Duration::from_millis(50));
    let events = std::sync::Arc::clone(&bx);
    std::thread::spawn(move || while events.next_born(3_000).is_some() {});
    let lines = std::io::BufReader::new(shell.stdout.take().unwrap()).lines();
    let kid: u32 = lines.map_while(Result::ok).find_map(|l| l.split("kid ").nth(1)?.trim().parse().ok()).expect("the kid's pid");
    let said = String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned();
    let boxed = bx.holds(kid);
    let _ = std::process::Command::new("taskkill").args(["/F", "/T", "/PID", &shell.id().to_string()]).output();
    let _ = shell.wait();
    assert!(said.contains("grew 240 MB"), "a warning nobody heard froze the box: {said}");
    assert!(boxed, "a birth nobody heard left the program out of every box");
}

/// Attack of 2026-12-23: a job the door had admitted (a 4 GB virtual machine) counted in the box of the program that
/// started it, and that program was refused memory the machine had. With a sentinel sharing the room again, and
/// with none (one allocation is faster than any sentinel). 200 MB of room to grow, as the real one keeps its floor.
#[cfg(windows)]
#[test]
fn a_job_of_the_door_never_takes_the_room_of_its_asker() {
    for heard in [true, false] {
        let name = format!("Local\\admit-asker-test-{}-{heard}", std::process::id());
        let ledger = std::env::temp_dir().join(format!("admit-asker-{}-{heard}", std::process::id()));
        std::fs::create_dir_all(&ledger).unwrap();
        let bx = std::sync::Arc::new(admit::AppsBox::open(&name, admit::decide::room::Room::plan(0, 0, 0, None, 200)).unwrap());
        let dir = ledger.clone();
        bx.door_from(move || {
            let lines = std::fs::read_dir(&dir).unwrap().filter_map(|f| std::fs::read_to_string(f.ok()?.path()).ok());
            lines.filter_map(|l| l.split_whitespace().find(|w| w.starts_with("Global\\admit-job-")).map(str::to_string)).collect()
        });
        if heard {
            let events = std::sync::Arc::clone(&bx);
            std::thread::spawn(move || while events.next_born(5_000).is_some() {});
        }
        let asker = role_cmd("door:400:300:120").env("ADMIT_APPS_BOX", &name).env("ADMIT_LEDGER", &ledger).stdout(std::process::Stdio::piped()).spawn().unwrap();
        bx.adopt(asker.id()).expect("boxed");
        let out = asker.wait_with_output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        let _ = std::fs::remove_dir_all(&ledger);
        assert!(said.contains("job true asker true"), "sentinel listening {heard}: {said}");
    }
}

/// The same, for what a job gains WHILE it runs: a job of 160 MB raised to 240 leaves its asker the box's own 200 MB of
/// room. The asker takes 260 MB beside the 130 of its job: 390, past the 200 + 160 the box had at the start,
/// inside 200 + 240. No sentinel: nobody else shares the room again.
#[cfg(windows)]
#[test]
fn a_job_raised_while_it_runs_never_takes_the_room_of_its_asker() {
    let name = format!("Local\\admit-raise-test-{}", std::process::id());
    let ledger = std::env::temp_dir().join(format!("admit-raise-{}", std::process::id()));
    std::fs::create_dir_all(&ledger).unwrap();
    std::fs::write(ledger.join("machine.conf"), "floor-mb 0\n").unwrap();
    let bx = admit::AppsBox::open(&name, exactly(200)).unwrap();
    let asker = role_cmd("raise:160:130:260").env("ADMIT_APPS_BOX", &name).env("ADMIT_LEDGER", &ledger).env("ADMIT_MACHINE_CONF", ledger.join("machine.conf")).stdout(std::process::Stdio::piped()).spawn().unwrap();
    bx.adopt(asker.id()).expect("boxed");
    let out = asker.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let _ = std::fs::remove_dir_all(&ledger);
    assert!(said.contains("raised Some(240) asker true"), "{said}");
}

/// The same attack on Linux, through systemd (DESIGN.md section 3): a slice capped by MemoryMax holds every
/// process started in it, together (a fork bomb is one total). Root only (CI job with ADMIT_REQUIRE_CEILING).
#[cfg(target_os = "linux")]
#[test]
fn a_capped_slice_holds_its_processes_together() {
    if std::env::var_os("ADMIT_REQUIRE_CEILING").is_none() {
        eprintln!("not measured: needs root and systemd (ADMIT_REQUIRE_CEILING=1)");
        return;
    }
    let slice = format!("admit-box-test-{}.slice", std::process::id());
    admit::set_slice(&slice, &["MemoryMax=96M".to_string(), "MemorySwapMax=0".to_string()]).unwrap();
    let run = |mb: u32| {
        Command::new("systemd-run")
            .args(["--quiet", "--wait", "--collect", "--slice", &slice, "--setenv", &format!("{ROLE}=eat:{mb}")])
            .arg(me())
            .args(["--exact", "role", "--quiet"])
            .status()
            .unwrap()
    };
    assert!(run(32).success(), "a small program fits");
    assert!(!run(300).success(), "a big one is stopped by the slice, not the machine");
    let _ = Command::new("systemctl").args(["stop", &slice]).status();
}

/// Attacks of DESIGN.md section 8 held by the kernel: a RAM file system fills the WRITER's box (never escapes
/// it), and many small programs together are ONE total (a fork bomb). Root only, like the test above.
#[cfg(target_os = "linux")]
#[test]
fn a_capped_slice_holds_its_processes_together_tmpfs_and_fork_bomb() {
    if std::env::var_os("ADMIT_REQUIRE_CEILING").is_none() {
        eprintln!("not measured: needs root and systemd (ADMIT_REQUIRE_CEILING=1)");
        return;
    }
    let slice = format!("admit-box-attack-{}.slice", std::process::id());
    admit::set_slice(&slice, &["MemoryMax=96M".to_string(), "MemorySwapMax=0".to_string()]).unwrap();
    let run = |role: &str| {
        Command::new("systemd-run")
            .args(["--quiet", "--wait", "--collect", "--slice", &slice, "--setenv", &format!("{ROLE}={role}")])
            .arg(me())
            .args(["--exact", "role", "--quiet"])
            .status()
            .unwrap()
            .success()
    };
    assert!(run("shm:16"), "a small RAM file fits");
    assert!(!run("shm:300"), "a RAM file bigger than the box is stopped in the box");
    assert!(run("many:2:16"), "a few small programs fit together");
    assert!(!run("many:8:40"), "eight programs of 40 MB are one total of 320 MB: stopped by the box");
    let _ = Command::new("systemctl").args(["stop", &slice]).status();
}

/// What the planner needs is readable on this OS: the machine's memory on all three (macOS by sysctl, so a
/// `small` profile applies there too); the system's part only where a box exists (macOS: none, said by `None`).
#[test]
fn the_machine_is_measured_not_described() {
    let (ram, _, left) = admit::machine_memory().expect("RAM readable");
    assert!(ram > 0 && left <= ram, "{ram} {left}");
    if cfg!(target_os = "macos") {
        assert!(admit::system_now_mb().is_none(), "macOS has no box: no system part to plan around");
        return;
    }
    assert!(admit::system_now_mb().is_some(), "the system's part");
}
